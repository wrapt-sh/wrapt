//! The SQL builder, filters, units and scan (plan DT4 A5, D8 to D11, D21). Pure: no ClickHouse.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use serde_json::{Value, json};
use wrapt_analytics::compile::filters::predicate;
use wrapt_analytics::compile::sql::{Dbs, SqlBuilder, json_path, quote_ident};
use wrapt_analytics::compile::units::unit_expr;
use wrapt_analytics::compile::{FilterAt, Scan, Scope, floor_minute, scan_sql};
use wrapt_analytics_api::{Filter, FilterOp, MetricUnit, SqlValue};

fn dbs() -> Dbs {
    Dbs::new("t1_analytics", "t1_dim").unwrap()
}

fn scope() -> Scope {
    let mut slugs = BTreeMap::new();
    slugs.insert("shop".to_owned(), 7_u16);
    Scope::series(dbs(), "toucan", vec![7, 8], slugs, false)
}

fn filter(field: &str, op: FilterOp, value: Option<Value>) -> Filter {
    Filter {
        field: field.to_owned(),
        op,
        value,
    }
}

const ALL_OPS: [FilterOp; 12] = [
    FilterOp::Eq,
    FilterOp::Neq,
    FilterOp::In,
    FilterOp::NotIn,
    FilterOp::Gt,
    FilterOp::Gte,
    FilterOp::Lt,
    FilterOp::Lte,
    FilterOp::Contains,
    FilterOp::NotContains,
    FilterOp::IsSet,
    FilterOp::IsNotSet,
];

fn operand_for(op: FilterOp, scalar: &Value, list: &Value) -> Option<Value> {
    match op {
        FilterOp::In | FilterOp::NotIn => Some(list.clone()),
        FilterOp::IsSet | FilterOp::IsNotSet => None,
        _ => Some(scalar.clone()),
    }
}

/// Every operator over one field, as `op: sql` and the parameters, for the snapshot.
fn render(field: &str, scalar: &Value, list: &Value, ops: &[FilterOp]) -> String {
    let mut out = String::new();
    for op in ops {
        let mut b = SqlBuilder::new();
        let f = filter(field, *op, operand_for(*op, scalar, list));
        match predicate(&mut b, &scope(), &f, "/filters/0") {
            Ok(sql) => {
                out.push_str(&format!("{}: {sql}\n", op.as_str()));
                for p in b.params() {
                    out.push_str(&format!("    {} = {:?}\n", p.name, p.value));
                }
            }
            Err(e) => out.push_str(&format!(
                "{}: ERROR {} {}\n",
                op.as_str(),
                e.pointer,
                e.code
            )),
        }
    }
    out
}

#[test]
fn parameters_are_numbered_and_typed() {
    let mut b = SqlBuilder::new();
    assert_eq!(b.param(SqlValue::String("x".into())), "{p1:String}");
    assert_eq!(
        b.param(SqlValue::UInt16Array(vec![1, 2])),
        "{p2:Array(UInt16)}"
    );
    assert_eq!(b.param(SqlValue::Float64(1.5)), "{p3:Float64}");
    assert_eq!(
        b.param(SqlValue::Float64Array(vec![1.5])),
        "{p4:Array(Float64)}"
    );
    assert_eq!(
        b.param(SqlValue::DateTime64(1_000)),
        "{p5:DateTime64(3, 'UTC')}"
    );
    assert_eq!(b.param(SqlValue::UInt64(3)), "{p6:UInt64}");
    let names: Vec<&str> = b.params().iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["p1", "p2", "p3", "p4", "p5", "p6"]);
}

#[test]
fn identifiers_are_validated_and_back_quoted() {
    assert_eq!(quote_ident("amount").unwrap(), "`amount`");
    assert_eq!(quote_ident("$x_1").unwrap(), "`$x_1`");
    for bad in [
        "",
        "a b",
        "a`b",
        "a;b",
        "1a",
        "a.b",
        "a\"b",
        "é",
        &"a".repeat(65),
    ] {
        assert!(quote_ident(bad).is_err(), "{bad:?}");
    }
    assert_eq!(
        json_path("properties", &["a".to_owned(), "b_c".to_owned()]).unwrap(),
        "properties.`a`.`b_c`"
    );
    assert!(json_path("properties", &["a".to_owned(), "b c".to_owned()]).is_err());
    assert!(json_path("properties", &[]).is_err());
    assert!(Dbs::new("ok_db", "dim; DROP").is_err());
}

#[test]
fn event_column_operators() {
    insta::assert_snapshot!(
        "op_text_column",
        render("country", &json!("DE"), &json!(["DE", "FR"]), &ALL_OPS)
    );
    insta::assert_snapshot!(
        "op_number_column",
        render("screen_width", &json!(1440), &json!([1440, 1024]), &ALL_OPS)
    );
    insta::assert_snapshot!(
        "op_bool_column",
        render(
            "is_internal",
            &json!(true),
            &json!([true]),
            &[FilterOp::Eq, FilterOp::Neq, FilterOp::In, FilterOp::IsSet]
        )
    );
    insta::assert_snapshot!(
        "op_enum_column",
        render(
            "schema_status",
            &json!("planned"),
            &json!(["planned"]),
            &[FilterOp::Eq, FilterOp::Neq, FilterOp::IsSet]
        )
    );
}

/// DT5 D12: `starts_with` is a case-sensitive prefix test on text, with the value as a parameter.
#[test]
fn starts_with_compiles_to_a_parameterised_prefix_test_on_text_only() {
    let one = |field: &str, value: Option<Value>| {
        let mut b = SqlBuilder::new();
        let f = filter(field, FilterOp::StartsWith, value);
        let sql = predicate(&mut b, &scope(), &f, "/filters/0");
        (sql, b.params().to_vec())
    };
    let (sql, params) = one("path", Some(json!("/docs/")));
    assert_eq!(sql.unwrap(), "(startsWith(path, {p1:String}))");
    assert_eq!(params[0].value, SqlValue::String("/docs/".into()));
    let (sql, _) = one("properties.cart.plan", Some(json!("te")));
    assert_eq!(
        sql.unwrap(),
        "(startsWith(ifNull(toString(properties.`cart`.`plan`), ''), {p1:String}))"
    );
    // The dimension attributes are semijoins on the positive predicate.
    let (sql, _) = one("account.plan", Some(json!("te")));
    assert!(sql.unwrap().contains("startsWith("));
    // Never a fallback to eq: numbers, booleans, empty text and a missing value are refused.
    for (field, value) in [
        ("screen_width", Some(json!("14"))),
        ("is_internal", Some(json!("t"))),
        ("path", Some(json!(""))),
        ("path", Some(json!(3))),
        ("path", Some(json!(["/a"]))),
        ("path", None),
    ] {
        let (sql, _) = one(field, value.clone());
        let e = sql.unwrap_err();
        assert_eq!(
            (e.pointer.as_str(), e.code.as_str()),
            ("/filters/0/value", "invalid_value"),
            "{field} {value:?}"
        );
    }
}

#[test]
fn json_property_operators_cast_by_operator() {
    insta::assert_snapshot!(
        "op_property_string",
        render(
            "properties.cart.plan",
            &json!("team"),
            &json!(["team", "pro"]),
            &ALL_OPS
        )
    );
    insta::assert_snapshot!(
        "op_property_number",
        render(
            "properties.amount",
            &json!(20),
            &json!([10, 20.5]),
            &[
                FilterOp::Eq,
                FilterOp::Neq,
                FilterOp::In,
                FilterOp::NotIn,
                FilterOp::Gt,
                FilterOp::Gte,
                FilterOp::Lt,
                FilterOp::Lte
            ]
        )
    );
}

#[test]
fn property_filter_maps_slugs_to_ids() {
    insta::assert_snapshot!(
        "op_property_slug",
        render(
            "property",
            &json!("shop"),
            &json!(["shop", "unknown"]),
            &[FilterOp::Eq, FilterOp::Neq, FilterOp::In, FilterOp::NotIn]
        )
    );
}

#[test]
fn dimension_filters_are_semijoins_on_the_positive_predicate() {
    insta::assert_snapshot!(
        "dim_account",
        render(
            "account.plan",
            &json!("team"),
            &json!(["team", "pro"]),
            &[
                FilterOp::Eq,
                FilterOp::Neq,
                FilterOp::In,
                FilterOp::NotIn,
                FilterOp::IsSet,
                FilterOp::IsNotSet
            ]
        )
    );
    insta::assert_snapshot!(
        "dim_account_name_and_date",
        format!(
            "{}{}",
            render(
                "account.name",
                &json!("Acme"),
                &json!([]),
                &[FilterOp::Contains]
            ),
            render(
                "account.created_at",
                &json!("2026-09-01"),
                &json!([]),
                &[FilterOp::Gte]
            )
        )
    );
    insta::assert_snapshot!(
        "dim_company",
        format!(
            "{}{}{}",
            render(
                "company.industry",
                &json!("software"),
                &json!(["software"]),
                &[FilterOp::Eq, FilterOp::NotIn]
            ),
            render(
                "company.key",
                &json!("C-4"),
                &json!([]),
                &[FilterOp::Eq, FilterOp::Neq]
            ),
            render("company.id", &json!("x"), &json!([]), &[FilterOp::IsSet])
        )
    );
    insta::assert_snapshot!(
        "dim_person",
        render(
            "person.first_touch_channel",
            &json!("search"),
            &json!(["search"]),
            &[FilterOp::Eq, FilterOp::Neq]
        )
    );
    // The shorthand resolves like the long form.
    let mut a = SqlBuilder::new();
    let mut c = SqlBuilder::new();
    let short = predicate(
        &mut a,
        &scope(),
        &filter("account.plan", FilterOp::Eq, Some(json!("x"))),
        "/f",
    )
    .unwrap();
    let long = predicate(
        &mut c,
        &scope(),
        &filter("account.properties.plan", FilterOp::Eq, Some(json!("x"))),
        "/f",
    )
    .unwrap();
    assert_eq!(short, long);
}

#[test]
fn unknown_fields_and_bad_operands_are_errors_with_pointers() {
    let mut b = SqlBuilder::new();
    let e = predicate(
        &mut b,
        &scope(),
        &filter("password", FilterOp::Eq, Some(json!("x"))),
        "/filters/3",
    )
    .unwrap_err();
    assert_eq!(
        (e.pointer.as_str(), e.code.as_str()),
        ("/filters/3/field", "unknown_field")
    );
    let e = predicate(
        &mut b,
        &scope(),
        &filter("properties.a b", FilterOp::Eq, Some(json!("x"))),
        "/filters/0",
    )
    .unwrap_err();
    assert_eq!(e.pointer, "/filters/0/field");
    // A string field refuses an ordering operator and a number.
    for (field, op, value) in [
        ("country", FilterOp::Gt, json!("D")),
        ("country", FilterOp::Eq, json!(1)),
        ("screen_width", FilterOp::Contains, json!("1")),
        ("is_internal", FilterOp::Eq, json!("yes")),
        ("country", FilterOp::In, json!("DE")),
        ("country", FilterOp::In, json!(["DE", 1])),
    ] {
        let mixed = value.is_array();
        let e = predicate(
            &mut b,
            &scope(),
            &filter(field, op, Some(value)),
            "/filters/1",
        )
        .unwrap_err();
        // A mixed list points at the item that does not suit.
        let pointer = if field == "country" && op == FilterOp::In && mixed {
            "/filters/1/value/1"
        } else {
            "/filters/1/value"
        };
        assert_eq!(e.pointer, pointer, "{field} {op:?}");
    }
}

fn scan_of(scope: &Scope, filters: &[Filter]) -> String {
    let mut b = SqlBuilder::new();
    let events = vec!["signup".to_owned()];
    let at: Vec<FilterAt<'_>> = filters
        .iter()
        .enumerate()
        .map(|(i, f)| FilterAt {
            filter: f,
            pointer: format!("/filters/{i}"),
        })
        .collect();
    scan_sql(
        &mut b,
        scope,
        &Scan {
            select: vec![("t".to_owned(), "timestamp".to_owned())],
            events: &events,
            events_pointer: "/event".to_owned(),
            filters: at,
            from: Some("2026-10-01T00:00:00Z".parse().unwrap()),
            to: "2026-10-08T00:00:00Z".parse().unwrap(),
            extra: Vec::new(),
            joins: Vec::new(),
        },
    )
    .unwrap()
}

#[test]
fn default_exclusions_depend_on_the_use() {
    let series = scan_of(&scope(), &[]);
    for needle in [
        "is_bot = 0",
        "is_internal = 0",
        "environment = {",
        "consent_analytics != 'denied'",
        "property_id IN {",
        "namespace = {",
        "LIMIT 1 BY uuid",
    ] {
        assert!(series.contains(needle), "{needle} in {series}");
    }
    assert!(!series.contains("'exempt'"), "{series}");

    let mut person = scope();
    person.person_level = true;
    let person = scan_of(&person, &[]);
    assert!(person.contains("consent_analytics != 'exempt'"), "{person}");

    let mut explorer = scope();
    explorer.dedupe = false;
    assert!(!scan_of(&explorer, &[]).contains("LIMIT 1 BY"));

    let mut open = scope();
    open.include_internal = true;
    open.environment = Some("staging".into());
    let open_sql = scan_of(&open, &[]);
    assert!(!open_sql.contains("is_internal = 0"), "{open_sql}");
    assert!(open_sql.contains("environment = {"));
    insta::assert_snapshot!("scan_series", series);
}

#[test]
fn unit_expressions() {
    insta::assert_snapshot!(
        "units",
        [
            MetricUnit::Account,
            MetricUnit::Company,
            MetricUnit::User,
            MetricUnit::Visitor,
            MetricUnit::Session
        ]
        .iter()
        .map(|u| {
            let e = unit_expr(*u, &dbs());
            format!(
                "{}: key={} valid={:?} person_level={}\n",
                u.as_str(),
                e.key,
                e.valid,
                e.person_level
            )
        })
        .collect::<String>()
    );
}

#[test]
fn unknown_event_names_are_refused() {
    let mut b = SqlBuilder::new();
    let events = vec!["ok_event".to_owned(), "Bad Event".to_owned()];
    let e = scan_sql(
        &mut b,
        &scope(),
        &Scan {
            select: vec![("t".to_owned(), "timestamp".to_owned())],
            events: &events,
            events_pointer: "/event".to_owned(),
            filters: Vec::new(),
            from: None,
            to: "2026-10-08T00:00:00Z".parse().unwrap(),
            extra: Vec::new(),
            joins: Vec::new(),
        },
    )
    .unwrap_err();
    assert_eq!(e.pointer, "/event/1");
}

#[test]
fn now_relative_bounds_round_down_to_the_minute() {
    let ts: wrapt_core::Timestamp = "2026-10-28T12:34:56.789Z".parse().unwrap();
    assert_eq!(
        floor_minute(ts),
        "2026-10-28T12:34:00Z"
            .parse::<wrapt_core::Timestamp>()
            .unwrap()
    );
}

mod injection {
    use super::*;
    use proptest::prelude::*;
    use wrapt_analytics::compile::sql::Compiled;

    const SENTINEL: &str = "@@inj@@";

    fn operand(strategy_text: &str, op: FilterOp) -> Option<Value> {
        let text = format!("{SENTINEL}{strategy_text}");
        match op {
            FilterOp::In | FilterOp::NotIn => Some(json!([text, format!("{text}2")])),
            FilterOp::IsSet | FilterOp::IsNotSet => None,
            _ => Some(json!(text)),
        }
    }

    fn all_params_text(b: &SqlBuilder) -> String {
        format!("{:?}", b.params())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn filter_values_appear_only_as_parameters(
            text in "[^\\x00]{0,40}",
            op_index in 0usize..12,
            field_index in 0usize..5,
        ) {
            let fields = ["country", "properties.a", "account.plan", "person.email_domain", "company.industry"];
            let op = ALL_OPS[op_index];
            let f = filter(fields[field_index], op, operand(&text, op));
            let mut b = SqlBuilder::new();
            if let Ok(sql) = predicate(&mut b, &scope(), &f, "/filters/0") {
                prop_assert!(!sql.contains(SENTINEL), "{sql}");
                let _ = all_params_text(&b);
            }
        }

        #[test]
        fn event_names_are_refused_or_parameters(name in "[^\\x00]{0,40}") {
            let name = format!("{SENTINEL}{name}");
            let mut b = SqlBuilder::new();
            let events = vec![name.clone()];
            let result = scan_sql(&mut b, &scope(), &Scan {
                select: vec![("t".to_owned(), "timestamp".to_owned())],
                events: &events,
                events_pointer: "/event".to_owned(),
                filters: Vec::new(),
                from: None,
                to: "2026-10-08T00:00:00Z".parse().unwrap(),
                extra: Vec::new(),
                joins: Vec::new(),
            });
            // The sentinel is not a valid event-name character, so every name is refused.
            prop_assert!(result.is_err());
            let leaked = b.params().iter().any(|p| format!("{:?}", p.value).contains(SENTINEL));
            prop_assert!(!leaked);
        }

        #[test]
        fn valid_event_names_are_parameters_only(name in "[a-z_$][a-z0-9_.]{0,20}") {
            let mut b = SqlBuilder::new();
            let events = vec![name.clone()];
            let sql = scan_sql(&mut b, &scope(), &Scan {
                select: vec![("t".to_owned(), "timestamp".to_owned())],
                events: &events,
                events_pointer: "/event".to_owned(),
                filters: Vec::new(),
                from: None,
                to: "2026-10-08T00:00:00Z".parse().unwrap(),
                extra: Vec::new(),
                joins: Vec::new(),
            }).unwrap();
            let compiled = Compiled { sql: sql.clone(), params: b.params().to_vec() };
            prop_assert!(compiled.params.iter().any(|p| matches!(&p.value, SqlValue::StringArray(v) if *v == events)));
            // A name made of SQL-looking text is still only a parameter: the statement is the
            // same one whatever the name.
            let mut other = SqlBuilder::new();
            let other_events = vec!["zz".to_owned()];
            let other_sql = scan_sql(&mut other, &scope(), &Scan {
                select: vec![("t".to_owned(), "timestamp".to_owned())],
                events: &other_events,
                events_pointer: "/event".to_owned(),
                filters: Vec::new(),
                from: None,
                to: "2026-10-08T00:00:00Z".parse().unwrap(),
                extra: Vec::new(),
                joins: Vec::new(),
            }).unwrap();
            prop_assert_eq!(sql, other_sql);
        }

        #[test]
        fn property_paths_are_refused_or_quoted_identifiers(path in "[^\\x00]{0,70}") {
            let field = format!("properties.{path}");
            let f = filter(&field, FilterOp::Eq, Some(json!("v")));
            let mut b = SqlBuilder::new();
            match predicate(&mut b, &scope(), &f, "/filters/0") {
                Err(_) => {}
                Ok(sql) => {
                    // Accepted paths are dotted lower-case identifiers; every segment is
                    // back-quoted in the statement.
                    for segment in path.split('.') {
                        prop_assert!(sql.contains(&format!("`{segment}`")), "{path} in {sql}");
                    }
                    prop_assert!(path.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$' || c == '.'));
                }
            }
        }
    }
}

// DT4a review B1: cohort metrics are person-level by use, whatever the unit (plan D10, ADR-0068).

fn cohort_sql_of(metric_type: &str, unit: &str) -> String {
    use wrapt_analytics::compile::metric::{MetricInput, compile_metric};
    use wrapt_analytics_api::{Grain, MetricSpec};
    let spec: MetricSpec = serde_json::from_value(json!({
        "slug": "m_c", "name": "C", "source": "product", "namespace": "toucan",
        "type": metric_type, "unit": unit, "grain": "week",
        "population": {"anchor": {"event": "signup"}},
        "outcome": {"event": "purchase"},
        "window": {"from": "anchor", "offset": "1d", "length": "7d"},
    }))
    .unwrap();
    let d = dbs();
    let segments: Vec<String> = Vec::new();
    let compiled = compile_metric(&MetricInput {
        spec: &spec,
        dbs: &d,
        property_ids: vec![7],
        property_slugs: BTreeMap::new(),
        segments: &segments,
        filters: &[],
        grain: Grain::Week,
        timezone: "UTC",
        from: "2026-09-07T00:00:00Z".parse().unwrap(),
        to: "2026-09-14T00:00:00Z".parse().unwrap(),
    })
    .unwrap();
    compiled.compiled.sql
}

#[test]
fn visitor_unit_cohort_metrics_exclude_exempt_consent() {
    for metric_type in ["retention", "conversion"] {
        for unit in ["visitor", "account", "session"] {
            let sql = cohort_sql_of(metric_type, unit);
            assert!(
                sql.contains("consent_analytics != 'exempt'"),
                "{metric_type}/{unit}: {sql}"
            );
        }
    }
}

#[test]
fn the_revenue_database_is_a_plain_identifier_and_defaults_to_revenue_api() {
    let dbs = Dbs::new("a", "d").unwrap();
    assert_eq!(dbs.revenue_api, "revenue_api");
    let prefixed = dbs.with_revenue_api("t9_revenue_api").unwrap();
    assert_eq!(prefixed.revenue_api, "t9_revenue_api");
    assert!(
        Dbs::new("a", "d")
            .unwrap()
            .with_revenue_api("x; DROP TABLE y")
            .is_err()
    );
}

#[test]
fn revenue_series_take_identifiers_from_the_allow_list_and_values_as_parameters() {
    use wrapt_analytics::compile::metric::{MetricInput, compile_metric};
    use wrapt_analytics_api::{Grain, MetricSpec};
    let spec = |fact: Value| -> MetricSpec {
        serde_json::from_value(json!({
            "slug": "rev_x", "name": "Rev", "source": "revenue", "namespace": "toucan",
            "type": "sum", "unit": "account", "fact": fact,
        }))
        .unwrap()
    };
    let compile = |spec: &MetricSpec| {
        let d = dbs().with_revenue_api("t1_revenue_api").unwrap();
        compile_metric(&MetricInput {
            spec,
            dbs: &d,
            property_ids: vec![1],
            property_slugs: BTreeMap::new(),
            segments: &[],
            filters: &[],
            grain: Grain::Day,
            timezone: "UTC",
            from: "2026-01-01T00:00:00Z".parse().unwrap(),
            to: "2026-02-01T00:00:00Z".parse().unwrap(),
        })
    };
    let good = spec(
        json!({"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
        "filters": [{"field": "kind", "op": "eq", "value": "new' OR 1=1 --"}]}),
    );
    let c = compile(&good).unwrap();
    assert!(
        c.compiled
            .sql
            .contains("t1_revenue_api.account_revenue_facts")
    );
    assert!(!c.compiled.sql.contains("OR 1=1"));
    assert!(
        c.compiled
            .params
            .iter()
            .any(|p| p.value == SqlValue::String("new' OR 1=1 --".to_owned()))
    );
    for (fact, code) in [
        (
            json!({"view": "facts", "column": "mrr_delta_cents; DROP", "time": "event_ts"}),
            "invalid_column",
        ),
        (
            json!({"view": "facts", "column": "mrr_delta_cents", "time": "first_paid_at"}),
            "invalid_time_column",
        ),
        (
            json!({"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                   "filters": [{"field": "stripe_customer_id", "op": "eq", "value": "x"}]}),
            "unknown_field",
        ),
    ] {
        let err = compile(&spec(fact)).unwrap_err();
        assert_eq!(err.code, code, "{err:?}");
    }
}

// A2-6: the cookie-less visitor key follows the collection-time (property-local) salt day, which
// the event's cookie-less `person_id` carries; the UTC date of the timestamp splits one identity.
#[test]
fn the_visitor_key_does_not_use_the_utc_date() {
    let key = unit_expr(MetricUnit::Visitor, &dbs()).key;
    assert!(!key.contains("toDate("), "{key}");
    assert!(
        key.contains("h:") && key.contains("toString(person_id)"),
        "{key}"
    );
}

// A2-3: a session-unit event metric keys cookie-less events by their derived session.
#[test]
fn a_session_unit_series_includes_cookieless_sessions() {
    use wrapt_analytics::compile::metric::{MetricInput, compile_metric};
    use wrapt_analytics_api::{Grain, MetricSpec};
    let spec: MetricSpec = serde_json::from_value(json!({
        "slug": "m_s", "name": "S", "source": "web", "namespace": "toucan",
        "type": "ratio", "unit": "session",
        "numerator": {"type": "unique", "event": "signup"},
        "denominator": {"type": "unique", "event": "$pageview"},
    }))
    .unwrap();
    let d = dbs();
    let compiled = compile_metric(&MetricInput {
        spec: &spec,
        dbs: &d,
        property_ids: vec![7],
        property_slugs: BTreeMap::new(),
        segments: &[],
        filters: &[],
        grain: Grain::Day,
        timezone: "UTC",
        from: "2026-09-07T00:00:00Z".parse().unwrap(),
        to: "2026-09-14T00:00:00Z".parse().unwrap(),
    })
    .unwrap();
    let sql = compiled.compiled.sql;
    assert!(sql.contains("ASOF LEFT JOIN"), "{sql}");
    assert!(sql.contains("cs_key"), "{sql}");
    assert!(!sql.contains("AND session_id != ''"), "{sql}");
    assert!(!sql.contains("(session_id != '')"), "{sql}");
}
