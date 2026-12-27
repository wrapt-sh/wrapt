//! Plans of the meetings list order and the speaker foreign key (performance plan PF-12, PF-24):
//! the default list walks `meeting_sort_at_idx` with no sort, and deleting a speaker finds its
//! segments through `transcript_segment_speaker_idx`.

use wrapt_testkit::explain::{assert_plan_lacks, assert_plan_uses_index, explain};

use crate::support::{Fx, user};

/// `n` imported meetings with spread start times; every fifth has no actual start.
async fn seed_meetings(fx: &Fx, n: i64) {
    sqlx::query(
        "INSERT INTO meetings.meeting (id, number, title, created_by, updated_by, created_via,
            updated_via, created_from, actual_start, scheduled_start, created_at, project_id)
         SELECT md5('meeting-' || g)::uuid, 50000 + g, 'Fictional sync ' || g, $1, $1,
            '{\"type\":\"system\"}', '{\"type\":\"system\"}', 'calendar',
            CASE WHEN g % 5 <> 0 THEN timestamptz '2026-01-01' + g * interval '37 minutes' END,
            timestamptz '2026-01-01' + g * interval '37 minutes',
            timestamptz '2026-01-01' + g * interval '37 minutes',
            '01930000-0000-7000-8000-00000000de01'::uuid
           FROM generate_series(1, $2) g",
    )
    .bind(user(1).as_uuid())
    .bind(n)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::raw_sql("ANALYZE meetings.meeting")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn index_state(fx: &Fx, name: &str) -> Option<(bool, bool)> {
    sqlx::query_as(
        "SELECT i.indisvalid, i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
          JOIN pg_namespace s ON s.oid = c.relnamespace WHERE s.nspname = 'meetings' AND c.relname = $1",
    )
    .bind(name)
    .fetch_optional(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_default_list_reads_the_sort_index_without_a_sort() {
    let fx = Fx::new().await;
    seed_meetings(&fx, 3000).await;
    // `list` in crates/modules/meetings/impl/src/read.rs for the default query: the Content
    // predicate is replaced by the visibility column it narrows, the clock is a literal.
    let plan = explain(
        &mut fx.test.admin().acquire().await.unwrap(),
        "SELECT m.* FROM meetings.meeting m
          WHERE m.merged_into IS NULL AND m.deleted_at IS NULL AND m.visibility = 'org'
            AND (m.actual_start IS NOT NULL OR m.scheduled_start IS NULL
                 OR m.scheduled_start <= timestamptz '2026-10-24 12:00:00+00')
          ORDER BY COALESCE(m.actual_start, m.scheduled_start, m.created_at) DESC, m.id DESC
          LIMIT 51",
    )
    .await;
    assert_plan_uses_index(&plan, "meeting_sort_at_idx");
    assert_plan_lacks(&plan, "Sort");
}

#[tokio::test]
async fn the_speaker_index_exists_and_serves_the_foreign_key_lookup() {
    let fx = Fx::new().await;
    seed_meetings(&fx, 20).await;
    assert_eq!(
        index_state(&fx, "transcript_segment_speaker_idx").await,
        Some((true, true)),
        "the index is missing or not valid"
    );
    sqlx::raw_sql(
        "INSERT INTO meetings.capture (id, meeting_id, provider, provider_ref)
           SELECT md5('capture-' || g)::uuid, md5('meeting-' || g)::uuid, 'granola', 'cap-' || g
             FROM generate_series(1, 20) g;
         INSERT INTO meetings.transcript (id, meeting_id, capture_id, version, content_hash)
           SELECT md5('transcript-' || g)::uuid, md5('meeting-' || g)::uuid, md5('capture-' || g)::uuid, 1, 'h'
             FROM generate_series(1, 20) g;
         INSERT INTO meetings.transcript_speaker (id, transcript_id, label)
           SELECT md5('speaker-' || g)::uuid, md5('transcript-' || g)::uuid, 'Speaker ' || g
             FROM generate_series(1, 20) g;
         INSERT INTO meetings.transcript_segment (transcript_id, seq, speaker_id, start_ms, end_ms, text)
           SELECT md5('transcript-' || t)::uuid, s, md5('speaker-' || t)::uuid, s * 1000, s * 1000 + 900, 'Fictional words'
             FROM generate_series(1, 20) t, generate_series(1, 1000) s;
         ANALYZE meetings.transcript_segment",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    // The statement the foreign-key trigger runs when a speaker is deleted.
    let plan = explain(
        &mut fx.test.admin().acquire().await.unwrap(),
        &format!(
            "SELECT 1 FROM ONLY meetings.transcript_segment x WHERE speaker_id = '{}'::uuid FOR KEY SHARE OF x",
            sqlx::query_scalar::<_, uuid::Uuid>("SELECT md5('speaker-1')::uuid")
                .fetch_one(fx.test.admin())
                .await
                .unwrap()
        ),
    )
    .await;
    assert_plan_uses_index(&plan, "transcript_segment_speaker_idx");
    assert_plan_lacks(&plan, "Seq Scan");
}
