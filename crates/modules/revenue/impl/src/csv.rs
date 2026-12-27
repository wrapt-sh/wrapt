//! CSV of the tables and of the monthly MRR and movement series (REV-FR-21), served for
//! `Accept: text/csv` with the same authorization as the JSON. Amounts are minor units, rates
//! basis points; text cells that a spreadsheet could run as a formula are prefixed with `'`.
//! Customer emails appear only in the rows the caller may already see (the DTOs carry them only
//! for `dc:crm.pii`).

use wrapt_revenue_api::{
    CashflowReport, ChurnReport, CohortMatrix, CustomerList, MeteredReport, MovementList,
    MovementRow, MovementSeries, MrrSeries,
};

/// One cell, quoted when it holds a comma, a quote or a line break.
#[must_use]
pub fn cell(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

/// A text cell: defused against spreadsheet formulas, then quoted as needed.
#[must_use]
pub fn text(value: &str) -> String {
    if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        cell(&format!("'{value}"))
    } else {
        cell(value)
    }
}

fn opt(value: Option<&str>) -> String {
    value.map_or_else(String::new, text)
}

fn num(value: Option<i64>) -> String {
    value.map_or_else(String::new, |n| n.to_string())
}

fn table(header: &str, rows: impl IntoIterator<Item = Vec<String>>) -> String {
    let mut out = String::from(header);
    out.push('\n');
    for row in rows {
        out.push_str(&row.join(","));
        out.push('\n');
    }
    out
}

/// The MRR series.
#[must_use]
pub fn mrr_series(series: &MrrSeries) -> String {
    table(
        "period,mrr_cents,arr_cents,currency",
        series.items.iter().map(|p| {
            vec![
                p.period.clone(),
                p.mrr_cents.to_string(),
                p.arr_cents.to_string(),
                text(&series.currency),
            ]
        }),
    )
}

/// The movement series.
#[must_use]
pub fn movement_series(series: &MovementSeries) -> String {
    table(
        "period,new_cents,expansion_cents,reactivation_cents,contraction_cents,churn_cents,net_cents,currency",
        series.items.iter().map(|b| {
            vec![
                b.period.clone(),
                b.new_cents.to_string(),
                b.expansion_cents.to_string(),
                b.reactivation_cents.to_string(),
                b.contraction_cents.to_string(),
                b.churn_cents.to_string(),
                b.net_cents.to_string(),
                text(&series.currency),
            ]
        }),
    )
}

fn movement_table(items: &[MovementRow]) -> String {
    table(
        "at,customer,company,kind,mrr_delta_cents,mrr_before_cents,mrr_after_cents,billing_interval,plan,currency,detail",
        items.iter().map(|m| {
            vec![
                m.at.to_string(),
                text(&m.customer.name),
                m.customer
                    .company
                    .as_ref()
                    .map_or_else(String::new, |c| text(&format!("{} ({})", c.name, c.key))),
                m.kind.clone(),
                m.mrr_delta_cents.to_string(),
                m.mrr_before_cents.to_string(),
                m.mrr_after_cents.to_string(),
                opt(m.billing_interval.as_deref()),
                opt(m.plan.as_deref()),
                opt(m.currency.as_deref()),
                opt(m.detail.as_deref()),
            ]
        }),
    )
}

/// Movements (largest, activities).
#[must_use]
pub fn movements(list: &MovementList) -> String {
    movement_table(&list.items)
}

/// Customers.
#[must_use]
pub fn customers(list: &CustomerList) -> String {
    table(
        "customer,company,email,plan,billing_interval,seats,mrr_cents,currency,paying_since,status,cohort",
        list.items.iter().map(|c| {
            vec![
                text(&c.customer.name),
                c.customer
                    .company
                    .as_ref()
                    .map_or_else(String::new, |x| text(&format!("{} ({})", x.name, x.key))),
                opt(c.email.as_deref()),
                opt(c.plan.as_deref()),
                opt(c.billing_interval.as_deref()),
                c.seats.to_string(),
                c.mrr_cents.to_string(),
                text(&c.currency),
                opt(c.paying_since.as_deref()),
                c.status.clone(),
                opt(c.cohort.as_deref()),
            ]
        }),
    )
}

/// The cohort matrix, one row per cell.
#[must_use]
pub fn cohorts(matrix: &CohortMatrix) -> String {
    table(
        "cohort,size,initial_mrr_cents,offset,customers,mrr_cents,revenue_retention_bp,logo_retention_bp,currency",
        matrix.cohorts.iter().flat_map(|row| {
            row.cells.iter().map(|cell| {
                vec![
                    row.cohort.clone(),
                    row.size.to_string(),
                    row.initial_mrr_cents.to_string(),
                    cell.offset.to_string(),
                    cell.customers.to_string(),
                    cell.mrr_cents.to_string(),
                    cell.revenue_retention_bp.to_string(),
                    cell.logo_retention_bp.to_string(),
                    text(&matrix.currency),
                ]
            })
        }),
    )
}

/// A table of the cash flow: `series`, `prepayments` or `windows`; `None` for another name.
#[must_use]
pub fn cashflow(report: &CashflowReport, which: &str) -> Option<String> {
    let currency = text(&report.currency);
    Some(match which {
        "series" => table(
            "date,monthly_cents,prepayments_cents,refunds_cents,fees_cents,currency",
            report.series.iter().map(|d| {
                vec![
                    d.date.clone(),
                    d.monthly_cents.to_string(),
                    d.prepayments_cents.to_string(),
                    d.refunds_cents.to_string(),
                    d.fees_cents.to_string(),
                    currency.clone(),
                ]
            }),
        ),
        "prepayments" => table(
            "date,customer,what,amount_cents,currency",
            report.prepayments.iter().map(|p| {
                vec![
                    p.date.clone(),
                    text(&p.customer.name),
                    text(&p.what),
                    p.amount_cents.to_string(),
                    currency.clone(),
                ]
            }),
        ),
        "windows" => table(
            "key,label,from,to,gross_cents,refunds_cents,fees_cents,net_cents,currency",
            report.windows.iter().map(|w| {
                vec![
                    w.key.clone(),
                    text(&w.label),
                    opt(w.from.as_deref()),
                    w.to.clone(),
                    w.gross_cents.to_string(),
                    w.refunds_cents.to_string(),
                    w.fees_cents.to_string(),
                    w.net_cents.to_string(),
                    currency.clone(),
                ]
            }),
        ),
        _ => return None,
    })
}

/// A table of the churn report: `series`, `churned` or `reactivated`; `None` for another name.
#[must_use]
pub fn churn(report: &ChurnReport, which: &str) -> Option<String> {
    Some(match which {
        "series" => table(
            "period,start_mrr_cents,churned_customers,churn_cents,contraction_cents,expansion_cents,reactivation_cents,gross_mrr_churn_bp,net_mrr_churn_bp,currency",
            report.series.iter().map(|b| {
                vec![
                    b.period.clone(),
                    b.start_mrr_cents.to_string(),
                    b.churned_customers.to_string(),
                    b.churn_cents.to_string(),
                    b.contraction_cents.to_string(),
                    b.expansion_cents.to_string(),
                    b.reactivation_cents.to_string(),
                    num(b.gross_mrr_churn_bp),
                    num(b.net_mrr_churn_bp),
                    text(&report.currency),
                ]
            }),
        ),
        "churned" => movement_table(&report.churned),
        "reactivated" => movement_table(&report.reactivated),
        _ => return None,
    })
}

/// Metered revenue.
#[must_use]
pub fn metered(report: &MeteredReport) -> String {
    table(
        "date,plan_key,product_name,paid_cents,open_cents,lines,currency",
        report.items.iter().map(|r| {
            vec![
                r.date.clone(),
                text(&r.plan_key),
                text(&r.product_name),
                r.paid_cents.to_string(),
                r.open_cents.to_string(),
                r.lines.to_string(),
                text(&report.currency),
            ]
        }),
    )
}
