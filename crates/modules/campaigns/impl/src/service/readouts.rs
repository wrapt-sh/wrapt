//! Readout windows: listing, taking (only when due, amendment A5) and waiving with a reason.
//! The windows themselves are derived (`windows.rs`); a row in `campaigns.readout` marks one.

use serde_json::Value;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignsError, DraftReadout, Readout, ReadoutKind, ReadoutRecordedV1, ReadoutWindow,
    TakeReadout, UserRef, WaiveReadout, WindowKey, WindowState, WindowWaiver,
};
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, Date};

use super::measurement::Frozen as Snapshot;
use super::write::agent_direct;
use super::{Failure, Service, in_tx, invalid, is_agent, require_row, unavailable};
use crate::events::facets;
use crate::repo::{self, CampaignRow, ReadoutRow};
use crate::windows::{Taken, Window, WindowFacts, date_of, derive};

const MAX_DOC_BYTES: usize = 100_000;

/// The campaign's windows on `today`, from its dates and its readout rows.
pub(crate) fn windows_of(row: &CampaignRow, rows: &[ReadoutRow], today: Date) -> Vec<Window> {
    let taken: Vec<Taken> = rows
        .iter()
        .filter_map(|r| {
            Some(Taken {
                key: WindowKey::parse(&r.window_key)?,
                kind: ReadoutKind::parse(&r.kind)?,
                at: r.taken_at,
                id: r.id,
                base: r.base_date,
            })
        })
        .collect();
    derive(
        &WindowFacts {
            start: row.start_date,
            launched: row.launched_at.map(date_of),
            stopped: row.stopped_at.map(date_of),
            completed: row.completed_at.map(date_of),
        },
        &taken,
        today,
    )
}

/// The reader's view of frozen numbers: the won stage's amount is revenue (`dc:revenue`), held
/// by the reader now, not by whoever froze the snapshot (PRD-12 section 11).
pub(crate) fn for_reader(cx: &Ctx, mut numbers: Value) -> Value {
    if cx.principal().data_classes.contains(DataClass::Revenue) {
        return numbers;
    }
    if let Some(stages) = numbers
        .get_mut("funnel")
        .and_then(|f| f.get_mut("stages"))
        .and_then(Value::as_array_mut)
    {
        for stage in stages.iter_mut().filter(|s| s["key"] == "won") {
            if let Some(o) = stage.as_object_mut() {
                o.insert("amount".to_owned(), Value::Null);
            }
        }
    }
    numbers
}

fn waiver_reason(r: &ReadoutRow) -> String {
    r.text
        .as_ref()
        .and_then(|t| t.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

impl Service {
    pub(crate) async fn readouts_in(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<ReadoutWindow>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        let rows = repo::readouts(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let windows = windows_of(&row, &rows, date_of(cx.now()));
        let ids: Vec<Uuid> = rows.iter().map(|r| r.author_id).collect();
        let people = self.user_refs(ids).await?;
        Ok(windows
            .into_iter()
            .map(|w| {
                let waiver = (w.state == WindowState::Waived)
                    .then(|| {
                        let r = rows.iter().find(|r| Some(r.id) == w.readout_id)?;
                        Some(WindowWaiver {
                            reason: waiver_reason(r),
                            by: people.get(&r.author_id)?.clone(),
                            at: r.taken_at,
                        })
                    })
                    .flatten();
                let taken = w
                    .readout_id
                    .and_then(|id| rows.iter().find(|r| r.id == id))
                    .filter(|r| r.kind == "human");
                ReadoutWindow {
                    key: w.key,
                    base: w.base,
                    days: w.days,
                    due_date: w.due,
                    state: w.state,
                    taken_at: w.taken_at,
                    readout_id: w.readout_id,
                    waiver,
                    numbers: taken
                        .and_then(|r| r.numbers.clone())
                        .map(|n| for_reader(cx, n)),
                    data_through: taken.and_then(|r| r.data_through),
                    draft_verdict: taken.and_then(|r| r.draft_verdict.clone()),
                }
            })
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    fn readout_dto(
        cx: &Ctx,
        id: Uuid,
        window: WindowKey,
        kind: ReadoutKind,
        text: Option<Value>,
        at: wrapt_core::Timestamp,
        author: UserRef,
        frozen: Option<Snapshot>,
    ) -> Readout {
        let (numbers, data_through, draft_verdict) = frozen.map_or((None, None, None), |f| {
            (
                Some(for_reader(cx, f.numbers)),
                f.data_through,
                f.draft_verdict,
            )
        });
        Readout {
            id,
            window,
            taken_at: at,
            text,
            kind,
            author,
            numbers,
            data_through,
            draft_verdict,
        }
    }

    async fn author(&self, cx: &Ctx) -> Result<UserRef, CampaignsError> {
        let id = cx.actor().user_id().as_uuid();
        self.user_refs([id])
            .await?
            .remove(&id)
            .ok_or_else(|| unavailable("user"))
    }

    pub(crate) async fn take_readout_in(
        &self,
        cx: &Ctx,
        key: &str,
        window: WindowKey,
        input: TakeReadout,
    ) -> Result<Readout, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        // A readout is a person's judgement: an agent drafts one (`draft_readout`), never takes
        // or waives (ADR-0106).
        if is_agent(cx) {
            return Err(CampaignsError::AgentUnsupported.into());
        }
        if let Some(t) = &input.text
            && (!t.is_object() || t.to_string().len() > MAX_DOC_BYTES)
        {
            return Err(invalid("/text", "The text is a document object under 100 KB.").into());
        }
        // The numbers are read before the transaction (ports never run inside one); an adopted
        // draft brings its own frozen numbers instead.
        let fresh = if input.from_draft.is_none() {
            Some(self.freeze(cx, key, window).await?)
        } else {
            None
        };
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let (text, from_draft) = (input.text.clone(), input.from_draft);
        let (id, text, snap) = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, text, fresh) = (
                s.clone(),
                caller.clone(),
                key.clone(),
                text.clone(),
                fresh.clone(),
            );
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                let rows = repo::readouts(tx, row.id).await?;
                let w = windows_of(&row, &rows, date_of(cx.now()))
                    .into_iter()
                    .find(|w| w.key == window)
                    .ok_or(CampaignsError::WindowNotReady)?;
                if w.state != WindowState::Ready {
                    return Err(CampaignsError::WindowNotReady.into());
                }
                let draft = match from_draft {
                    Some(id) => Some(
                        repo::draft_readout(tx, row.id, id)
                            .await?
                            .filter(|d| d.window_key == window.as_str())
                            .ok_or_else(|| {
                                invalid("/from_draft", "No draft of this window has that id.")
                            })?,
                    ),
                    None => None,
                };
                let text = text.or_else(|| draft.as_ref().and_then(|d| d.text.clone()));
                let snap = match (&draft, fresh) {
                    (Some(d), _) => Snapshot {
                        numbers: d.numbers.clone().unwrap_or(Value::Null),
                        data_through: d.data_through,
                        draft_verdict: d.draft_verdict.clone(),
                    },
                    (None, Some(f)) => f,
                    (None, None) => return Err(CampaignsError::WindowNotReady.into()),
                };
                let id = repo::insert_readout(
                    tx,
                    &repo::NewReadout {
                        campaign: row.id,
                        window_key: window.as_str(),
                        kind: "human",
                        text: text.as_ref(),
                        numbers: Some(&snap.numbers),
                        data_through: snap.data_through,
                        draft_verdict: snap.draft_verdict.as_ref(),
                        author: cx.actor().user_id().as_uuid(),
                        at: cx.now(),
                        base_date: w.from,
                    },
                )
                .await?
                .ok_or(CampaignsError::WindowNotReady)?;
                s.emit(
                    tx,
                    "campaigns.readout.recorded",
                    &row,
                    &ReadoutRecordedV1 {
                        id,
                        window,
                        kind: "human".to_owned(),
                    },
                    facets(&row.status, &row.kind),
                )
                .await?;
                Ok((id, text, snap))
            })
        })
        .await?;
        Ok(Self::readout_dto(
            cx,
            id,
            window,
            ReadoutKind::Human,
            text,
            cx.now(),
            self.author(cx).await?,
            Some(snap),
        ))
    }

    /// Stores a draft readout with the numbers as they stand; it never takes the window.
    pub(crate) async fn draft_readout_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: DraftReadout,
    ) -> Result<Readout, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if !input.text.is_object() || input.text.to_string().len() > MAX_DOC_BYTES {
            return Err(invalid("/text", "The text is a document object under 100 KB.").into());
        }
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let window = input.window;
        let snap = self.freeze(cx, key, window).await?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let (text, frozen) = (input.text.clone(), snap.clone());
        let id = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, text, snap) = (
                s.clone(),
                caller.clone(),
                key.clone(),
                text.clone(),
                frozen.clone(),
            );
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                let rows = repo::readouts(tx, row.id).await?;
                let today = date_of(cx.now());
                let base = windows_of(&row, &rows, today)
                    .into_iter()
                    .find(|w| w.key == window)
                    .map_or(today, |w| w.from);
                let id = repo::insert_readout(
                    tx,
                    &repo::NewReadout {
                        campaign: row.id,
                        window_key: window.as_str(),
                        kind: "agent_draft",
                        text: Some(&text),
                        numbers: Some(&snap.numbers),
                        data_through: snap.data_through,
                        draft_verdict: snap.draft_verdict.as_ref(),
                        author: cx.actor().user_id().as_uuid(),
                        at: cx.now(),
                        base_date: base,
                    },
                )
                .await?
                .ok_or_else(|| unavailable("draft readout"))?;
                s.emit(
                    tx,
                    "campaigns.readout.recorded",
                    &row,
                    &ReadoutRecordedV1 {
                        id,
                        window,
                        kind: "agent_draft".to_owned(),
                    },
                    facets(&row.status, &row.kind),
                )
                .await?;
                Ok(id)
            })
        })
        .await?;
        Ok(Self::readout_dto(
            cx,
            id,
            window,
            ReadoutKind::AgentDraft,
            Some(input.text),
            cx.now(),
            self.author(cx).await?,
            Some(snap),
        ))
    }

    pub(crate) async fn waive_readout_in(
        &self,
        cx: &Ctx,
        key: &str,
        window: WindowKey,
        input: WaiveReadout,
    ) -> Result<Readout, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        // CM1: a readout is a person's judgement. Agents draft readouts from CM3a on; until
        // then neither taking nor waiving is theirs (ADR-0106).
        if is_agent(cx) {
            return Err(CampaignsError::AgentUnsupported.into());
        }
        let reason = input.reason.trim().to_owned();
        if reason.is_empty() || reason.chars().count() > 500 {
            return Err(
                invalid("/reason", "The reason is required, at most 500 characters.").into(),
            );
        }
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let why = reason.clone();
        let id = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, why) = (s.clone(), caller.clone(), key.clone(), why.clone());
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                let rows = repo::readouts(tx, row.id).await?;
                let w = windows_of(&row, &rows, date_of(cx.now()))
                    .into_iter()
                    .find(|w| w.key == window)
                    .ok_or_else(|| {
                        invalid("/window", "The campaign has no dates for this window.")
                    })?;
                if matches!(w.state, WindowState::Taken | WindowState::Waived) {
                    return Err(CampaignsError::Conflict.into());
                }
                // Before the launch the window counts from a plan: a waiver would not survive it.
                if !w.actual {
                    return Err(CampaignsError::WindowNotReady.into());
                }
                let id = repo::insert_waiver(
                    tx,
                    row.id,
                    window.as_str(),
                    &why,
                    cx.actor().user_id().as_uuid(),
                    cx.now(),
                    w.from,
                )
                .await?;
                s.emit(
                    tx,
                    "campaigns.readout.recorded",
                    &row,
                    &ReadoutRecordedV1 {
                        id,
                        window,
                        kind: "waiver".to_owned(),
                    },
                    facets(&row.status, &row.kind),
                )
                .await?;
                Ok(id)
            })
        })
        .await?;
        Ok(Self::readout_dto(
            cx,
            id,
            window,
            ReadoutKind::Waiver,
            Some(serde_json::json!({"reason": reason})),
            cx.now(),
            self.author(cx).await?,
            None,
        ))
    }
}
