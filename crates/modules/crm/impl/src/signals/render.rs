//! The line the CRM shows for a feed item (CC5 D4): a fixed English template per kind, filled from
//! the typed payload. A provider never supplies display text. The result is plain text: a page
//! path such as `/<script>` is kept as typed and never interpreted as markup.

use serde_json::Value;

/// A minus sign, not a hyphen, in front of negative amounts.
const MINUS: char = '\u{2212}';

fn int(payload: &Value, key: &str) -> Option<i64> {
    payload.get(key).and_then(Value::as_i64)
}

fn string<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(Value::as_str)
}

fn plural(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn pages(payload: &Value, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

/// `1,234` or `1,234.50`: whole units when the cents are zero.
fn amount(cents: i64) -> String {
    let cents = cents.unsigned_abs();
    let (units, rest) = (cents / 100, cents % 100);
    let digits = units.to_string();
    let mut grouped = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    if rest == 0 {
        grouped
    } else {
        format!("{grouped}.{rest:02}")
    }
}

fn money(currency: &str, cents: i64) -> String {
    let sign = if cents < 0 {
        MINUS.to_string()
    } else {
        "+".to_owned()
    };
    let symbol = match currency {
        "USD" => "$".to_owned(),
        "EUR" => "\u{20ac}".to_owned(),
        "GBP" => "\u{a3}".to_owned(),
        other => format!("{other} "),
    };
    format!("{sign}{symbol}{}", amount(cents))
}

fn movement_type(wire: &str) -> &'static str {
    match wire {
        "new" => "New",
        "expansion" => "Expansion",
        "contraction" => "Contraction",
        "churn" => "Churn",
        "reactivation" => "Reactivation",
        _ => "Movement",
    }
}

/// "Contraction -$300 MRR (130 -> 150 seats)"; inferred churn says "payment stopped".
fn revenue_movement(payload: &Value) -> Option<String> {
    let kind = movement_type(string(payload, "movement_type")?);
    let delta = int(payload, "mrr_delta_cents")?;
    let currency = string(payload, "currency").unwrap_or("USD");
    let mut notes: Vec<&str> = Vec::new();
    let inferred = payload
        .get("inferred")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if inferred && string(payload, "movement_type") == Some("churn") {
        notes.push("payment stopped");
    }
    if let Some(detail) = string(payload, "detail").filter(|d| !d.is_empty()) {
        notes.push(detail);
    }
    let mut text = format!("{kind} {} MRR", money(currency, delta));
    if !notes.is_empty() {
        text.push_str(&format!(" ({})", notes.join(", ")));
    }
    Some(text)
}

fn experiment_title(payload: &Value) -> Option<&str> {
    payload.pointer("/experiment/title").and_then(Value::as_str)
}

fn web_day(payload: &Value) -> Option<String> {
    let views = int(payload, "pageviews")?;
    let people = int(payload, "people")?;
    let mut text = format!(
        "{} from {}",
        plural(views, "pageview", "pageviews"),
        plural(people, "person", "people")
    );
    if let Some(top) = pages(payload, "key_pages").first() {
        text.push_str(&format!(", top page {top}"));
    }
    Some(text)
}

fn product_week(payload: &Value) -> Option<String> {
    let users = int(payload, "active_users_7d")?;
    Some(plural(users, "weekly active user", "weekly active users"))
}

fn ab_exposure(payload: &Value) -> Option<String> {
    let title = experiment_title(payload)?;
    let variant = string(payload, "variant")?;
    Some(format!("Exposed to {title}, variant {variant}"))
}

fn ab_decision(payload: &Value) -> Option<String> {
    let title = experiment_title(payload)?;
    let decision = string(payload, "decision")?;
    Some(match string(payload, "variant") {
        Some(variant) => format!("Decision on {title}: {decision}, variant {variant}"),
        None => format!("Decision on {title}: {decision}"),
    })
}

fn web_buying_signal(payload: &Value) -> Option<String> {
    let views = int(payload, "views")?;
    let shown = pages(payload, "pages");
    let mut list = shown
        .iter()
        .take(2)
        .cloned()
        .collect::<Vec<_>>()
        .join(" and ");
    if list.is_empty() {
        list = "buying pages".to_owned();
    }
    let period = match int(payload, "period_days") {
        Some(7) | None => "this week".to_owned(),
        Some(1) => "today".to_owned(),
        Some(days) => format!("in {days} days"),
    };
    Some(format!("Read {list} {views}\u{d7} {period}"))
}

fn health_words(wire: &str) -> &'static str {
    match wire {
        "at_risk" => "at risk",
        "dormant" => "dormant",
        _ => "healthy",
    }
}

fn pilot_drop(payload: &Value) -> Option<String> {
    let previous = int(payload, "previous")?;
    let current = int(payload, "current")?;
    if previous <= 0 {
        return None;
    }
    let pct = ((previous - current) * 100 + previous / 2) / previous;
    Some(format!(
        "Weekly active users {MINUS}{pct}% vs previous week ({previous} \u{2192} {current})"
    ))
}

fn signal(payload: &Value) -> Option<String> {
    match string(payload, "rule")? {
        "web_buying_signal" => web_buying_signal(payload),
        "product_account_created" => Some(format!(
            "New workspace {}",
            string(payload, "account_name")?
        )),
        "product_health_dropped" => Some(format!(
            "Workspace {} is {}",
            string(payload, "account_name")?,
            health_words(string(payload, "to")?)
        )),
        "pilot_activity_drop" => pilot_drop(payload),
        "revenue_movement" => revenue_movement(payload),
        "ab_exposure" => ab_exposure(payload),
        "ab_decision" => ab_decision(payload),
        _ => None,
    }
}

/// The text of an item of `kind`, or `None` for kinds the screens format themselves or a payload
/// that lacks what the template needs.
#[must_use]
pub(crate) fn text(kind: &str, payload: &Value) -> Option<String> {
    match kind {
        "web.day" => web_day(payload),
        "product.week" => product_week(payload),
        "revenue.movement" => revenue_movement(payload),
        "ab.exposure" => ab_exposure(payload),
        "ab.decision" => ab_decision(payload),
        "signal" => signal(payload),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn web_day_names_views_people_and_the_top_page() {
        let day = json!({"v": 1, "pageviews": 12, "people": 3, "key_pages": ["/pricing", "/docs"]});
        assert_eq!(
            text("web.day", &day).unwrap(),
            "12 pageviews from 3 people, top page /pricing"
        );
        let one = json!({"pageviews": 1, "people": 1, "key_pages": []});
        assert_eq!(text("web.day", &one).unwrap(), "1 pageview from 1 person");
    }

    #[test]
    fn product_week_names_weekly_active_users() {
        assert_eq!(
            text("product.week", &json!({"active_users_7d": 14})).unwrap(),
            "14 weekly active users"
        );
        assert_eq!(
            text("product.week", &json!({"active_users_7d": 1})).unwrap(),
            "1 weekly active user"
        );
    }

    #[test]
    fn revenue_movements_read_with_sign_amount_and_detail() {
        let movement = json!({"movement_type": "contraction", "mrr_delta_cents": -30000,
            "currency": "USD", "detail": "130 \u{2192} 150 seats", "inferred": false});
        assert_eq!(
            text("revenue.movement", &movement).unwrap(),
            "Contraction \u{2212}$300 MRR (130 \u{2192} 150 seats)"
        );
        let expansion =
            json!({"movement_type": "expansion", "mrr_delta_cents": 123456, "currency": "EUR"});
        assert_eq!(
            text("revenue.movement", &expansion).unwrap(),
            "Expansion +\u{20ac}1,234.56 MRR"
        );
    }

    #[test]
    fn inferred_churn_says_payment_stopped() {
        let churn = json!({"movement_type": "churn", "mrr_delta_cents": -15000, "currency": "USD", "inferred": true});
        assert_eq!(
            text("revenue.movement", &churn).unwrap(),
            "Churn \u{2212}$150 MRR (payment stopped)"
        );
        let with_detail = json!({"movement_type": "churn", "mrr_delta_cents": -15000, "currency": "USD",
            "inferred": true, "detail": "invoice 3 unpaid"});
        assert_eq!(
            text("revenue.movement", &with_detail).unwrap(),
            "Churn \u{2212}$150 MRR (payment stopped, invoice 3 unpaid)"
        );
    }

    #[test]
    fn experiments_read_with_title_variant_and_decision() {
        let exposure =
            json!({"experiment": {"ref": "AB-14", "title": "Pricing page"}, "variant": "B"});
        assert_eq!(
            text("ab.exposure", &exposure).unwrap(),
            "Exposed to Pricing page, variant B"
        );
        let decision =
            json!({"experiment": {"title": "Pricing page"}, "decision": "ship", "variant": "B"});
        assert_eq!(
            text("ab.decision", &decision).unwrap(),
            "Decision on Pricing page: ship, variant B"
        );
        let stop = json!({"experiment": {"title": "Pricing page"}, "decision": "stop"});
        assert_eq!(
            text("ab.decision", &stop).unwrap(),
            "Decision on Pricing page: stop"
        );
    }

    #[test]
    fn each_signal_rule_has_a_golden_line() {
        let cases = [
            (
                json!({"rule": "web_buying_signal", "pages": ["/pricing"], "views": 3, "period_days": 7}),
                "Read /pricing 3\u{d7} this week",
            ),
            (
                json!({"rule": "web_buying_signal", "pages": ["/pricing", "/docs", "/x"], "views": 9, "period_days": 14}),
                "Read /pricing and /docs 9\u{d7} in 14 days",
            ),
            (
                json!({"rule": "product_account_created", "account_name": "Kestrel QA"}),
                "New workspace Kestrel QA",
            ),
            (
                json!({"rule": "product_health_dropped", "account_name": "Kestrel QA", "to": "at_risk"}),
                "Workspace Kestrel QA is at risk",
            ),
            (
                json!({"rule": "pilot_activity_drop", "previous": 10, "current": 6}),
                "Weekly active users \u{2212}40% vs previous week (10 \u{2192} 6)",
            ),
            (
                json!({"rule": "revenue_movement", "movement_type": "churn", "mrr_delta_cents": -45000,
                    "currency": "USD", "inferred": false}),
                "Churn \u{2212}$450 MRR",
            ),
            (
                json!({"rule": "ab_exposure", "experiment": {"title": "Pricing page"}, "variant": "A"}),
                "Exposed to Pricing page, variant A",
            ),
            (
                json!({"rule": "ab_decision", "experiment": {"title": "Pricing page"}, "decision": "ship"}),
                "Decision on Pricing page: ship",
            ),
        ];
        for (payload, expected) in cases {
            assert_eq!(text("signal", &payload).unwrap(), expected, "{payload}");
        }
    }

    #[test]
    fn other_kinds_and_incomplete_payloads_have_no_text() {
        assert_eq!(text("meeting.held", &json!({})), None);
        assert_eq!(text("web.day", &json!({})), None);
        assert_eq!(text("signal", &json!({"rule": "made_up"})), None);
    }

    #[test]
    fn markup_in_a_page_path_stays_text() {
        let day = json!({"pageviews": 2, "people": 1, "key_pages": ["/<script>alert(1)</script>"]});
        let line = text("web.day", &day).unwrap();
        assert_eq!(
            line,
            "2 pageviews from 1 person, top page /<script>alert(1)</script>"
        );
        let signal = json!({"rule": "web_buying_signal", "pages": ["/<b>x</b>"], "views": 1, "period_days": 7});
        assert_eq!(
            text("signal", &signal).unwrap(),
            "Read /<b>x</b> 1\u{d7} this week"
        );
    }
}
