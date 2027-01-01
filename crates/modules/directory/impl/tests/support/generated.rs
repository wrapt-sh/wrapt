//! What the generated writes need: a generator, and the rows of a database.

use std::collections::BTreeMap;

use sqlx::PgPool;

/// A small generator of numbers, so that a seed is a whole test case.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x5851_f42d_4c95_7f2d)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }

    pub fn index(&mut self, n: usize) -> usize {
        usize::try_from(self.below(n as u64)).unwrap()
    }

    pub fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

/// Every row of the tables, by table.
pub type Dump = BTreeMap<String, Vec<String>>;

/// The rows of every table in `schemas`.
pub async fn dump(pool: &PgPool, schemas: &[&str]) -> Dump {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', n.nspname, c.relname) FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND NOT c.relispartition AND n.nspname = ANY($1)",
    )
    .bind(schemas)
    .fetch_all(pool)
    .await
    .unwrap();
    let mut out = Dump::new();
    for table in tables {
        let sql = format!("SELECT to_jsonb(t)::text FROM {table} t ORDER BY 1");
        let rows = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .unwrap();
        out.insert(table, rows);
    }
    out
}

/// Fails with the rows that only one of the two has.
pub fn assert_same(before: &Dump, now: &Dump, context: &dyn Fn() -> String) {
    for (table, rows) in now {
        let gone: Vec<_> = before[table].iter().filter(|r| !rows.contains(r)).collect();
        let come: Vec<_> = rows.iter().filter(|r| !before[table].contains(r)).collect();
        assert!(
            gone.is_empty() && come.is_empty(),
            "{table}\n- {gone:?}\n+ {come:?}\n{}",
            context()
        );
    }
}
