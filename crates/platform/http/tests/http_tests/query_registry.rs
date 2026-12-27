//! Construction rules of `FieldRegistry` (ADR-0004 D14) and the widgets fixture's registry.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_core::query::SortDir;
use wrapt_http::query::{Field, FieldRegistry, FieldType, Lifecycle, RegistryError};

fn base() -> wrapt_http::query::FieldRegistryBuilder {
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title").sortable())
}

#[test]
fn a_minimal_registry_builds() {
    let r = base().build().unwrap();
    assert_eq!(r.table(), "fx_widgets.widget");
    assert_eq!(r.alias(), "w");
    assert_eq!(r.id_column(), "w.id");
    assert!(r.field("title").is_some());
    assert!(r.field("nope").is_none());
    assert_eq!(r.field_names(), ["title"]);
}

#[test]
fn a_duplicate_field_is_rejected() {
    let err = base()
        .field(Field::new("title", FieldType::Text, "w.note"))
        .build()
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::DuplicateField(ref n) if n == "title"),
        "{err:?}"
    );
}

#[test]
fn bad_names_are_rejected() {
    for bad in [
        "",
        "Title",
        "1st",
        "has-dash",
        "has space",
        "über",
        "a.b",
        "_x",
    ] {
        let err = base()
            .field(Field::new(bad, FieldType::Text, "w.x"))
            .build()
            .unwrap_err();
        assert!(
            matches!(err, RegistryError::InvalidName(_)),
            "{bad}: {err:?}"
        );
    }
    for good in ["a", "due_on", "p2", "x_1_y"] {
        base()
            .field(Field::new(good, FieldType::Text, "w.x"))
            .build()
            .unwrap();
    }
}

#[test]
fn the_name_linked_is_reserved() {
    let err = base()
        .field(Field::new("linked", FieldType::Text, "w.x"))
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::ReservedName(_)), "{err:?}");
}

#[test]
fn bad_aliases_and_tables_are_rejected() {
    for alias in ["", "W", "1w", "w-x", "w.x", "w w"] {
        let err = FieldRegistry::builder("widgets", "fx_widgets.widget", alias)
            .id_column("w.id")
            .build()
            .unwrap_err();
        assert!(
            matches!(err, RegistryError::InvalidAlias(_)),
            "{alias}: {err:?}"
        );
    }
    for table in [
        "widget",
        "a.b.c",
        "Fx.widget",
        "fx.wid get",
        "fx.",
        ".w",
        "fx.w;drop",
    ] {
        let err = FieldRegistry::builder("widgets", table, "w")
            .id_column("w.id")
            .build()
            .unwrap_err();
        assert!(
            matches!(err, RegistryError::InvalidTable(_)),
            "{table}: {err:?}"
        );
    }
    FieldRegistry::builder("widgets", "fx_widgets.widget", "_w1")
        .id_column("_w1.id")
        .build()
        .unwrap();
}

#[test]
fn the_id_column_must_belong_to_the_alias() {
    let err = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("x.id")
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::InvalidColumn(_)), "{err:?}");
    let err = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .build()
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::InvalidColumn(_)),
        "missing id column: {err:?}"
    );
    let err = base().number_column("w.n; drop").build().unwrap_err();
    assert!(matches!(err, RegistryError::InvalidColumn(_)), "{err:?}");
}

#[test]
fn sortable_and_groupable_follow_the_type() {
    let t = |ty: FieldType| Field::new("x", ty, "w.x");
    // Sortable: everything but arrays and refs.
    assert!(
        base()
            .field(t(FieldType::TextArray).sortable())
            .build()
            .is_err()
    );
    assert!(
        base()
            .field(t(FieldType::Ref { prefixes: &["GD"] }).sortable())
            .build()
            .is_err()
    );
    for ty in [
        FieldType::Text,
        FieldType::Enum(&["a"]),
        FieldType::Number,
        FieldType::Date,
        FieldType::Instant,
        FieldType::User,
    ] {
        base().field(t(ty).sortable()).build().unwrap();
    }
    // Groupable: enum, number, date, user. Not text, instant, arrays or refs.
    for ty in [
        FieldType::Enum(&["a"]),
        FieldType::Number,
        FieldType::Date,
        FieldType::User,
    ] {
        base().field(t(ty).groupable()).build().unwrap();
    }
    for ty in [
        FieldType::Text,
        FieldType::Instant,
        FieldType::TextArray,
        FieldType::Ref { prefixes: &["GD"] },
    ] {
        let err = base().field(t(ty).groupable()).build().unwrap_err();
        assert!(
            matches!(err, RegistryError::NotGroupable(_)),
            "{ty:?}: {err:?}"
        );
    }
    let err = base()
        .field(t(FieldType::TextArray).sortable())
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::NotSortable(_)), "{err:?}");
}

#[test]
fn enums_and_refs_need_valid_declarations() {
    let t = |ty: FieldType| Field::new("x", ty, "w.x");
    assert!(base().field(t(FieldType::Enum(&[]))).build().is_err());
    assert!(
        base()
            .field(t(FieldType::Enum(&["a", "a"])))
            .build()
            .is_err()
    );
    assert!(
        base()
            .field(t(FieldType::Ref { prefixes: &[] }))
            .build()
            .is_err()
    );
    assert!(
        base()
            .field(t(FieldType::Ref { prefixes: &["gd"] }))
            .build()
            .is_err()
    );
    assert!(
        base()
            .field(t(FieldType::Ref {
                prefixes: &["GD", "WG"]
            }))
            .build()
            .is_ok()
    );
}

#[test]
fn default_sort_names_sortable_fields() {
    base().default_sort("title", SortDir::Desc).build().unwrap();
    let err = base()
        .default_sort("nope", SortDir::Asc)
        .build()
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::UnknownDefaultSort(_)),
        "{err:?}"
    );
    let err = base()
        .field(Field::new("note", FieldType::Text, "w.note"))
        .default_sort("note", SortDir::Asc)
        .build()
        .unwrap_err();
    assert!(matches!(err, RegistryError::NotSortable(_)), "{err:?}");
}

#[test]
fn lifecycle_and_text_search_are_kept() {
    let r = base()
        .lifecycle(Lifecycle {
            archived_at: Some("w.archived_at"),
            deleted_at: Some("w.deleted_at"),
        })
        .text_search(&["w.title", "w.note"])
        .linked()
        .build()
        .unwrap();
    assert_eq!(r.lifecycle().deleted_at, Some("w.deleted_at"));
    assert_eq!(r.text_search(), ["w.title", "w.note"]);
    assert!(r.allows_linked());
    assert!(!base().build().unwrap().allows_linked());
}

#[test]
fn the_widgets_registry_builds() {
    let r = wrapt_fixture_widgets::http::fields();
    assert_eq!(r.table(), "fx_widgets.widget");
    assert_eq!(r.alias(), "w");
    assert_eq!(r.id_column(), "w.id");
    assert_eq!(r.number_column(), Some("w.number"));
    assert_eq!(r.text_search(), ["w.title", "w.note"]);
    assert!(r.allows_linked());
    assert_eq!(r.lifecycle().archived_at, Some("w.archived_at"));
    assert_eq!(r.lifecycle().deleted_at, Some("w.deleted_at"));
    for name in [
        "title",
        "note",
        "status",
        "priority",
        "due_on",
        "created_at",
        "updated_at",
        "assignee",
        "gadget",
        "labels",
        "archived_at",
    ] {
        assert!(r.field(name).is_some(), "{name}");
    }
    assert_eq!(r.default_sort().len(), 1);
    assert_eq!(r.default_sort()[0].field, "created_at");
    assert_eq!(r.default_sort()[0].dir, SortDir::Desc);
}

#[test]
fn custom_field_names_accept_exactly_one_identifier_after_custom() {
    for name in ["custom.kind", "custom.expected_effect", "custom.a0_b"] {
        base()
            .field(Field::new(name, FieldType::Text, "w.x"))
            .build()
            .unwrap();
    }
    for name in [
        "other.kind",
        "custom.",
        "custom._kind",
        "custom.1kind",
        "custom.Kind",
        "custom.kind.name",
        "custom..kind",
        ".custom.kind",
    ] {
        assert!(
            matches!(
                base()
                    .field(Field::new(name, FieldType::Text, "w.x"))
                    .build(),
                Err(RegistryError::InvalidName(_))
            ),
            "{name}"
        );
    }
}

#[test]
fn scoped_expressions_build_only_for_filter_fields() {
    for sql in [
        "w.assignee = {me}",
        "EXISTS (SELECT 1 FROM fx_widgets.widget x WHERE {visible:x})",
        "CASE WHEN {visible:_x1} THEN {me} END",
    ] {
        base()
            .field(Field::new("scoped", FieldType::Text, sql))
            .build()
            .unwrap();
        let error = base()
            .field(Field::new("scoped", FieldType::Text, sql).sortable())
            .build()
            .unwrap_err();
        assert!(
            error.to_string().contains("scoped") && error.to_string().contains("sort"),
            "{error}"
        );
        let error = base()
            .field(Field::new("scoped", FieldType::Number, sql).groupable())
            .build()
            .unwrap_err();
        assert!(
            error.to_string().contains("scoped") && error.to_string().contains("group"),
            "{error}"
        );
    }
}

#[test]
fn unknown_or_malformed_expression_placeholders_are_registry_errors() {
    for sql in [
        "{who}",
        "{visible:}",
        "{visible:w.x}",
        "{visible:x-y}",
        "{visible: x}",
        "{visible:x",
        "w.id = {me",
        "{me}}",
        "}",
        "{{me}}",
        "{me:foo}",
        "{visible:x;drop}",
    ] {
        let error = base()
            .field(Field::new("scoped", FieldType::Text, sql))
            .build()
            .unwrap_err();
        assert!(
            error.to_string().contains("scoped") && error.to_string().contains("placeholder"),
            "{sql}: {error}"
        );
    }
}

#[test]
fn sql_literals_with_braces_are_not_scoped_expressions() {
    for sql in [
        "coalesce(w.note, '{}')",
        "coalesce(w.note, '{me}')",
        "coalesce(w.note, 'it''s {literal}')",
        r"coalesce(w.note, E'it\'s {literal}')",
        "w.\"{literal}\"",
        "coalesce(w.note, $$ {literal} $$)",
        "coalesce(w.note, $tag$ {literal} $tag$)",
        "w.note /* {literal} /* {nested} */ */",
        "w.note -- {literal}\n",
    ] {
        base()
            .field(Field::new("literal", FieldType::Text, sql).sortable())
            .build()
            .unwrap();
    }
}

#[test]
fn bool_fields_are_filter_only() {
    assert!(!FieldType::Bool.can_sort());
    assert!(!FieldType::Bool.can_group());
    base()
        .field(Field::new("blocked", FieldType::Bool, "FALSE"))
        .build()
        .unwrap();
    assert!(matches!(
        base()
            .field(Field::new("blocked", FieldType::Bool, "FALSE").sortable())
            .build(),
        Err(RegistryError::NotSortable(_))
    ));
    assert!(matches!(
        base()
            .field(Field::new("blocked", FieldType::Bool, "FALSE").groupable())
            .build(),
        Err(RegistryError::NotGroupable(_))
    ));
}

#[test]
fn date_placeholders_build_only_for_filter_expressions() {
    for sql in ["{date:today}", "{date:end_of_week}", "{date:+7d}"] {
        base()
            .field(Field::new("today", FieldType::Date, sql))
            .build()
            .unwrap();
        for field in [
            Field::new("today", FieldType::Date, sql).sortable(),
            Field::new("today", FieldType::Date, sql).groupable(),
        ] {
            assert!(matches!(
                base().field(field).build(),
                Err(RegistryError::ScopedOrdering(_))
            ));
        }
    }
    for sql in ["{date:now}", "{date:}", "{date: today}", "{date:+100000d}"] {
        assert!(matches!(
            base()
                .field(Field::new("today", FieldType::Date, sql))
                .build(),
            Err(RegistryError::InvalidPlaceholder { .. })
        ));
    }
}

#[test]
fn group_sources_validate_shape_placeholders_and_key_types() {
    let field = |sql, key| {
        Field::new("labels", FieldType::TextArray, "w.labels").group_lateral(sql, key, true)
    };
    for sql in [
        "",
        "  ",
        "SELECT l AS v",
        "(SELECT l AS v",
        "SELECT l AS v)",
    ] {
        assert!(
            base().field(field(sql, FieldType::Text)).build().is_err(),
            "{sql}"
        );
    }
    for sql in [
        "(SELECT {who} AS v)",
        "(SELECT {date:now} AS v)",
        "(SELECT {visible:x.y} AS v)",
    ] {
        assert!(
            matches!(
                base().field(field(sql, FieldType::Text)).build(),
                Err(RegistryError::InvalidPlaceholder { .. })
            ),
            "{sql}"
        );
    }
    for key in [
        FieldType::TextArray,
        FieldType::Bool,
        FieldType::Ref { prefixes: &["WG"] },
        FieldType::Decimal,
        FieldType::Instant,
    ] {
        assert!(matches!(
            base().field(field("(SELECT w.title AS v)", key)).build(),
            Err(RegistryError::NotGroupable(_))
        ));
    }
    for key in [
        FieldType::Text,
        FieldType::Enum(&["a", "b"]),
        FieldType::Number,
        FieldType::Date,
        FieldType::User,
    ] {
        let registry = base()
            .field(field(
                " (SELECT {me} AS v, {date:end_of_week} AS o WHERE {visible:w}) ",
                key,
            ))
            .build()
            .unwrap();
        let labels = registry.field("labels").unwrap();
        assert!(labels.groupable);
        assert_eq!(labels.group_source.unwrap().key, key);
    }
    for key in [
        FieldType::Enum(&[]),
        FieldType::Enum(&["a", "a"]),
        FieldType::Enum(&[""]),
    ] {
        assert!(matches!(
            base().field(field("(SELECT w.title AS v)", key)).build(),
            Err(RegistryError::InvalidType { .. })
        ));
    }
    // The filter's type is independent of its source key's type, including refs and decimals.
    for ty in [
        FieldType::Ref { prefixes: &["WG"] },
        FieldType::Decimal,
        FieldType::Bool,
    ] {
        base()
            .field(Field::new("parent", ty, "w.gadget_id").group_lateral(
                "(SELECT w.title AS v)",
                FieldType::Text,
                false,
            ))
            .build()
            .unwrap();
    }
}

#[test]
fn decimal_fields_sort_but_cannot_group_by_value_or_as_source_keys() {
    assert!(FieldType::Decimal.can_sort());
    assert!(!FieldType::Decimal.can_group());
    base()
        .field(Field::new("price", FieldType::Decimal, "w.priority::numeric").sortable())
        .build()
        .unwrap();
    assert!(matches!(
        base()
            .field(Field::new("price", FieldType::Decimal, "w.priority::numeric").groupable())
            .build(),
        Err(RegistryError::NotGroupable(_))
    ));
}

#[test]
fn id_fields_group_but_do_not_sort() {
    let t = || Field::new("project", FieldType::Id, "w.project_id").nullable();
    base().field(t().groupable()).build().unwrap();
    let err = base().field(t().sortable()).build().unwrap_err();
    assert!(matches!(err, RegistryError::NotSortable(_)), "{err:?}");
}
