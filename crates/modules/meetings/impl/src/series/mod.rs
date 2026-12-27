//! Series in Meetings (CC3 plan D8, D12): the rule inputs of a meeting's series, the settings and
//! their REST, and the follow-ups of an occurrence.

use std::collections::HashMap;

use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_meetings_api::SeriesImportMode;
use wrapt_meetings_api::dto::SeriesRef;

use crate::failure::Failure;
use crate::rules::SeriesRules;

pub(crate) mod followups;
pub(crate) mod settings;

/// What the series of `meeting` says to the import rules (the default without a series).
pub(crate) async fn rules_of(tx: &mut Tx, meeting: Uuid) -> Result<SeriesRules, Failure> {
    let found: Option<(String, bool)> = sqlx::query_as(
        "SELECT s.import_mode, s.one_on_one_standard FROM meetings.meeting m \
         JOIN meetings.series s ON s.id = m.series_id WHERE m.id = $1",
    )
    .bind(meeting)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(
        found.map_or_else(SeriesRules::default, |(mode, one)| SeriesRules {
            import_mode: SeriesImportMode::parse(&mode).unwrap_or(SeriesImportMode::Default),
            one_on_one_standard: one,
        }),
    )
}

/// Whether the series of `meeting` creates tasks on its own (MTG-FR-47).
pub(crate) async fn auto_creates(tx: &mut Tx, meeting: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE((SELECT s.auto_create_tasks FROM meetings.meeting m \
           JOIN meetings.series s ON s.id = m.series_id WHERE m.id = $1), false)",
    )
    .bind(meeting)
    .fetch_one(&mut **tx)
    .await?)
}

/// The series of each meeting among `ids`.
pub(crate) async fn refs_among(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, SeriesRef>, Failure> {
    let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT m.id, s.id, s.title FROM meetings.meeting m \
         JOIN meetings.series s ON s.id = m.series_id WHERE m.id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(meeting, id, title)| (meeting, SeriesRef { id, title }))
        .collect())
}
