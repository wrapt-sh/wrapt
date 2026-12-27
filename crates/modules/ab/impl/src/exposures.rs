//! The exposed units of one experiment phase (plan D14, D20; ADR-0071 section 6, ADR-0072): the
//! `exposed` CTE over `experiments.exposures_first` that C3's `compile_unit_values` takes as its
//! `ExposureSource`.

use wrapt_ab_api::ExperimentUnit;
use wrapt_core::Timestamp;

use crate::ports::{ExposureSpec, QueryParam, QueryValue};

/// True for a ClickHouse database name that is safe to put in SQL text unquoted.
fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// The units first exposed in `phase` of `experiment_key` at or before `as_of`, with the arm of
/// the first exposure, **crossovers dropped** (units seen in more than one variation).
///
/// `database` is the actual name of the `experiments` ClickHouse database (the runner may
/// prefix it in tests). The filter on `first_ts` is applied after the aggregation: the table
/// keeps one row per unit, so a later second variation of a unit that was first exposed before
/// `as_of` still makes it a crossover.
///
/// # Panics
/// When `database` is not a plain identifier; the name comes from the configuration, never from a
/// request.
#[must_use]
pub fn exposed_units(
    database: &str,
    experiment_key: &str,
    phase: i64,
    unit_type: ExperimentUnit,
    as_of: Timestamp,
) -> ExposureSpec {
    assert!(
        is_identifier(database),
        "not a database identifier: {database}"
    );
    let sql = format!(
        "SELECT namespace, unit_id, argMinMerge(first_variation) AS arm, min(first_ts) AS anchor_ts \
         FROM {database}.exposures_first \
         WHERE experiment_key = {{abx_key:String}} AND phase = {{abx_phase:UInt16}} \
         AND unit_type = {{abx_unit:String}} \
         GROUP BY namespace, unit_id \
         HAVING length(groupUniqArrayMerge(variations)) = 1 \
         AND min(first_ts) <= {{abx_as_of:DateTime64(3, 'UTC')}}"
    );
    ExposureSpec {
        experiment_key: experiment_key.to_owned(),
        phase,
        unit_type,
        sql,
        params: vec![
            QueryParam {
                name: "abx_key".to_owned(),
                value: QueryValue::String(experiment_key.to_owned()),
            },
            QueryParam {
                name: "abx_phase".to_owned(),
                value: QueryValue::UInt16(u16::try_from(phase).unwrap_or(u16::MAX)),
            },
            QueryParam {
                name: "abx_unit".to_owned(),
                value: QueryValue::String(unit_type.as_str().to_owned()),
            },
            QueryParam {
                name: "abx_as_of".to_owned(),
                value: QueryValue::DateTime64(as_of.as_jiff().as_millisecond()),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: i64) -> Timestamp {
        Timestamp::from_microsecond(ms * 1000).unwrap()
    }

    #[test]
    fn the_cte_yields_the_four_columns_and_binds_every_filter() {
        let spec = exposed_units("experiments", "AB-7", 2, ExperimentUnit::User, at(1_000));
        assert!(spec.sql.starts_with(
            "SELECT namespace, unit_id, argMinMerge(first_variation) AS arm, min(first_ts) AS anchor_ts FROM experiments.exposures_first"
        ));
        assert!(
            spec.sql
                .contains("HAVING length(groupUniqArrayMerge(variations)) = 1")
        );
        let names: Vec<&str> = spec.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["abx_key", "abx_phase", "abx_unit", "abx_as_of"]);
        for name in names {
            assert!(spec.sql.contains(&format!("{{{name}:")), "{name}");
        }
        assert_eq!(spec.params[1].value, QueryValue::UInt16(2));
        assert_eq!(spec.params[2].value, QueryValue::String("user".to_owned()));
        assert_eq!(spec.params[3].value, QueryValue::DateTime64(1_000));
        // Values never reach the SQL text.
        assert!(!spec.sql.contains("AB-7"));
    }

    #[test]
    fn a_test_prefix_database_name_is_accepted() {
        let spec = exposed_units(
            "t0123456789ab_experiments",
            "AB-1",
            1,
            ExperimentUnit::Visitor,
            at(0),
        );
        assert!(
            spec.sql
                .contains("FROM t0123456789ab_experiments.exposures_first")
        );
    }

    #[test]
    #[should_panic(expected = "not a database identifier")]
    fn a_database_name_with_sql_in_it_is_refused() {
        let _ = exposed_units(
            "experiments; DROP",
            "AB-1",
            1,
            ExperimentUnit::Visitor,
            at(0),
        );
    }
}
