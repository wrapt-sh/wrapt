# Revenue dbt project

The dbt project that turns Stripe raw data in ClickHouse into MRR, movements, churn, cohorts and cash flow. It is the SQL half of the Revenue module (PRD-09, ADR-0073).

## Layout

```
dbt_project.yml  project and profile name harness_revenue; methodology vars
models/
  staging/       stg_stripe__* : latest state of each Stripe object over revenue_raw
  marts/         MRR event stream, subscription_mrr, mrr_daily, customer_*, cohort_matrix*, cashflow_daily, ...
macros/          shared SQL (invoice_plan_rate_mrr, ...)
tests/           singular SQL tests (invariants)
synthetic/       fictional seed and scenario checks (not baked into the image)
src/             the crate's legacy-name guard test
```

## How it runs

- **Image.** `images/dbt/` builds `wrapt-dbt:<git sha>` with dbt Core and the ClickHouse adapter pinned, and this project baked in. The profile `harness_revenue` is rendered from the environment (`images/dbt/README.md`).
- **Locally.** `WRAPT_DBT_CH_PASSWORD=<any local password> images/dbt/run.sh all` starts a disposable ClickHouse, applies the schema of `wrapt-revenue-clickhouse`, loads the synthetic seed, runs `dbt build --exclude tag:real_data` and the scenario checks (`docs/dev-setup.md`, "Revenue dbt (DT7b)").
- **CI.** `.github/workflows/revenue-dbt.yml` runs the identifier guard, builds the image, then `dbt parse`, `dbt compile`, `dbt build --exclude tag:real_data` on the seed with the DT7c scenarios, the scenario checks, the frozen-input check (`run.sh cutoff`) and the equality check against an earlier commit (`run.sh equality`), on every pull request.
- **Production.** The `wrapt_revenue::build` job of DT7c runs the same image as a one-off task with `DBT_BUILD_SCHEMA=revenue_b<build id>` (ADR-0073 section 4).

## Variables and settings

- The methodology vars in `dbt_project.yml` (`mrr_amount_source`, `mrr_period_source`, `revenue_stopped_churn_days`, ...) are part of the methodology. A change goes through PRD-09 REV-FR-09.
- `excluded_email_patterns` has the repository default `%@internal.example`. The real patterns are passed at build time with `--vars` and are never committed.
- The reporting timezone is the ClickHouse session timezone. Set `DBT_REPORTING_TIMEZONE` (default `Europe/London`). Month boundaries follow it.
- Dictionaries `revenue_dict.seat_settings_dict` and `revenue_dict.price_overrides_dict` replace the source's per-tenant dictionaries. Keys are `source_id`.

## Rules of the models

- **Tombstones.** Staging selects the latest row per object, then drops objects whose latest row has `deleted = 1`.
- **Frozen inputs.** Every raw read goes through the macro `stripe_source(table)`, which hides rows fetched after the var `raw_cutoff` (default far in the future). Never call `source('stripe_raw', ...)` directly.
- **Exclusions.** The macro `excluded_customers()` joins the default patterns (every source) with the source's rows of `revenue_dict.exclusions`.
- **MRR overrides.** `subscription_mrr_events` applies `revenue_dict.subscription_mrr_overrides` in its final stage (macro `mrr_overrides()`, column `origin`).
- **Critical tests.** 18 invariant tests carry the tag `critical` (`dbt test --select tag:critical`); `CRITICAL_TESTS` in `src/lib.rs` pins the list.

## The `real_data` tag

An installation may add tests that hold figures of its own data. They carry the dbt tag `real_data`, and builds on the synthetic seed leave them out with `--exclude tag:real_data`. None ships with Wrapt.

## Enrichment is off

The `enrichment_raw` source, `stg_enrichment__companies` and the marts `enriched_customer_snapshot`, `customer_feature_vectors` and `churn_by_enrichment_cohort` are disabled in `dbt_project.yml`.
