//! `id!` must work from a downstream crate, which only has `wrapt_core` in scope.

wrapt_core::id!(
    /// A downstream id.
    pub NoteId
);

#[test]
fn macro_works_outside_the_defining_crate() {
    let id = NoteId::new();
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(serde_json::from_str::<NoteId>(&json).unwrap(), id);
    assert_eq!(id.to_string().parse::<NoteId>().unwrap(), id);
}

#[cfg(feature = "sqlx")]
#[test]
fn id_has_postgres_impls_through_core_alone() {
    fn assert_pg<T>()
    where
        T: for<'a> wrapt_core::__private::sqlx::Encode<'a, wrapt_core::__private::sqlx::Postgres>
            + for<'a> wrapt_core::__private::sqlx::Decode<'a, wrapt_core::__private::sqlx::Postgres>
            + wrapt_core::__private::sqlx::Type<wrapt_core::__private::sqlx::Postgres>
            + wrapt_core::__private::sqlx::postgres::PgHasArrayType,
    {
    }
    assert_pg::<NoteId>();
    assert_pg::<wrapt_core::Timestamp>();
    assert_pg::<wrapt_core::Date>();
    assert_pg::<wrapt_core::Version>();
    let ty = <NoteId as wrapt_core::__private::sqlx::Type<
        wrapt_core::__private::sqlx::Postgres,
    >>::type_info();
    assert_eq!(ty.to_string(), "UUID");
}
