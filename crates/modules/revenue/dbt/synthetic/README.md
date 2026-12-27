# Synthetic seed

Fictional Stripe data for the revenue dbt project (DT7b plan D7, ADR-0073 section 7). It is not
baked into the `wrapt-dbt` image; `images/dbt/run.sh seed` loads it into a disposable ClickHouse.

- Source id `demo`; every id carries the infix `DT7bSeed`; e-mails and domains end in `.example`.
- Objects follow Stripe API version `2024-11-20.acacia`, shaped like DT7a's fixtures
  (`crates/services/integrations/stripe/fixtures/acacia/`).
- `stripe/<table>.ndjson`: one line per fetched row, `{"fetched_at": ..., "object": {...}}` plus the
  envelope fields the typed columns need beyond the object (`invoice_id`, `customer_id`,
  `line_order` for invoice lines). Several rows may share an object id; the newest `fetched_at` wins.
- `load/<table>.sql`: the `INSERT ... SELECT ... FROM input('line String') FORMAT JSONAsString` that
  extracts the typed columns from the envelope. Each statement mirrors what the Stripe ingestion
  writer of DT7c must produce for the same table (DT7c note).
- `dict/seat_settings.ndjson`, `dict/price_overrides.ndjson`: rows for `revenue_dict`.
- `checks.sql`: the scenario checks of the base seed; `run.sh check` runs them against the build schema.
- `scenarios/` (DT7c, loaded by `run.sh seed --scenarios`, same layout; a line may carry `"source_id"` and
  `"deleted":1`): a customer that paid and was then deleted (`cus_DT7cSeed0001`), a deleted draft invoice, a second
  source `demo2` whose customer shares an e-mail with a `demo` customer (`cus_DT7cSeed0002`, `cus_DT7cSeed0003`; the
  exclusion row is for `demo` only), a customer and a rename fetched in 2026-06 (after the cutoff of `cutoff-checks.sql`),
  and three MRR overrides on base subscriptions. A third source `demo3` (ids `DT7cFix`) holds clones of base customers
  4 and 5 with five overrides: a future start, a future end, an open override on a canceled subscription, and two
  customers with two subscriptions each (override to 12000 and to 0). `scenario-checks.sql` and `cutoff-checks.sql` assert them. The
  equality check builds the base seed without them.

## Time

The models compare with `now()` and `today()` (inferred churn after `period_end` plus 35 days, cohort
spans, `mrr_daily` up to today), so results depend on the run date. The seed window is 2024-01 to
2025-12 and the checks assert only facts that hold on any run date after the window: movements up to
2025-10, MRR in closed months, non-empty marts. Every timestamp is at least a day from a month
boundary, so the reporting timezone (`DBT_REPORTING_TIMEZONE`, default `Europe/London`) cannot move an
event into another month. Churn events are placed by the models at the first day of a month in that
timezone ("first missed billing"), so `run.sh check` reads in the same timezone as the build.

## Catalogue

| Price | What | Amount |
|---|---|---|
| `price_DT7bSeed0001` | Team seat, monthly, tier `Team` | 1000 per seat |
| `price_DT7bSeed0002` | Team seat, yearly, tier `Team` | 12000 per seat |
| `price_DT7bSeed0003` | Enterprise agreement, one-time price used for manual invoices | 120000 |
| `price_DT7bSeed0004` | Priority support add-on, monthly | 2000 |
| `price_DT7bSeed0005` | Free viewers, monthly, licensed, unit amount 0 | 0 |

`dict/seat_settings.ndjson` sets the seat category key to `tier` and the unlimited-free threshold to
50 for `demo`. `dict/price_overrides.ndjson` classifies `price_DT7bSeed0004` as kind `other`, category
`Add-ons`. Months below are reporting-timezone months.

## Scenarios

| # | Customer | Plan | What happens | Expected movements and MRR |
|---|---|---|---|---|
| 1 | `cus_DT7bSeed0001` Quill Harbor Studio | monthly, 5 seats, support add-on from the 2024-09 renewal | starts 2024-01-10, pays every month to the end of the window; the add-on item joins on the 2024-09-10 cycle invoice | new 2024-01 (+5000); expansion 2024-09 (+2000); no other movement to 2025-10; MRR 5000 in 2024-06, 7000 in 2024-12; the add-on item is classified `other`/`Add-ons` by the override |
| 2 | `cus_DT7bSeed0002` Marlow Reed Workshop | monthly, 5 seats + 100 free viewers | starts 2024-02-12; on 2024-04-27 goes to 8 seats (halfway through the period, so the proration is exact), a `subscription_update` invoice carries the proration lines; 8 seats from the May renewal | new 2024-02 (+5000); expansion 2024-04 (+3000, booked on the update invoice); MRR 8000 in 2024-06; the viewers item is a free seat, unlimited (100 is at least the threshold 50) |
| 3 | `cus_DT7bSeed0003` Tallow Lane Press | monthly, 10 then 6 seats | starts 2024-01-15; the renewal on 2024-07-15 bills 6 seats; no raw invoice lines (the embedded lines of the invoice are used) | new 2024-01 (+10000); contraction 2024-07 (-4000); MRR 6000 in 2024-12 |
| 4 | `cus_DT7bSeed0004` Brindle Fields Cooperative | yearly, 5 seats | starts 2024-03-14, renews 2025-03-14 | new 2024-03 (+5000); no churn to 2025-10; MRR 5000 in 2024-06 and 2025-06 |
| 5 | `cus_DT7bSeed0005` Ashgrove Print Works | monthly, 4 seats | starts 2024-02-18; cancels at period end; last paid period ends 2024-08-18; Stripe marks it `canceled` that day | new 2024-02 (+4000); churn 2024-08 (-4000, at the end of the last paid period, 2024-08-18); MRR 0 in 2024-12 |
| 6 | `cus_DT7bSeed0006` Fennel Dock Trading | monthly, 3 seats | starts 2024-04-16; last paid cycle 2024-09-16; the 2024-10-16 invoice stays open, the subscription stays `past_due`, never `canceled` | new 2024-04 (+3000); inferred churn 2024-10 (-3000 at 2024-10-16, the end of the last paid period; revenue stopped for more than 35 days); MRR 0 in 2024-12 |
| 7 | `cus_DT7bSeed0007` Gorse Hollow Labs | monthly, 6 seats, two subscriptions | first subscription 2024-01-20, last paid cycle 2024-04-20, canceled at period end 2024-05-20; second subscription 2024-09-22 | new 2024-01 (+6000); churn 2024-05 (-6000); reactivation 2024-09 (+6000); MRR 0 in 2024-07, 6000 in 2024-12 |
| 8 | `cus_DT7bSeed0008` Saltmarsh Provisions | monthly, 2 seats, 10 % tax | starts 2024-05-11; every invoice has a charge and a balance transaction; 500 refunded on 2024-08-20; a dispute adjustment of -1500 on 2024-09-24; a payout on 2024-09-25 (excluded from cash flow) | new 2024-05 (+2000); MRR 2000 in 2024-12; cash flow: refunds 500 on 2024-08-20, balance -1500 on 2024-09-24, subscription cash 2200 on 2024-05-11, fees above 0 |
| 9 | `cus_DT7bSeed0009` Windrow Gardens | monthly, 5 seats, 100 % coupon | starts 2024-06-13; every invoice totals 0 | new 2024-06 with delta 0; MRR 0 in every month |
| 10 | `cus_DT7bSeed0010` Osprey Cove Consulting | manual yearly invoice, no subscription | one paid manual invoice for 120000 covering 2024-03-19 to 2025-03-19, renewed on 2025-03-19 | two manual items of one virtual `manual:` subscription at MRR 10000; a `new` +10000 in 2024-03 in the base event stream (the replay event source does not carry manual invoices to the customer marts); the charge is non-recurring cash on 2024-03-19 |

The checks also require every enabled mart to exist after `dbt build`, the marts the scenarios touch
to be non-empty, and the classification and cash-flow facts above.
