//! A fake `GoogleCalendar`, a builder of synthetic calendar events (fictional people at
//! `.example` domains) and a recording stand-in for the Inbox service.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::{
    GoogleCalendarEvent, GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1,
};
use wrapt_integrations_api::{ConnectionId, GoogleCalendar, IntegrationsError};
use wrapt_shell_api::{InboxDraft, InboxService, RaiseOutcome, ShellError};

use super::{notes::ts, user};

/// The calls `instances` received.
#[derive(Debug, Clone)]
pub struct InstancesCall {
    pub connection: ConnectionId,
    pub event_id: String,
    pub time_min: Timestamp,
    pub time_max: Timestamp,
}

#[derive(Default)]
pub struct FakeCalendar {
    answers: Mutex<HashMap<String, Vec<GoogleCalendarEvent>>>,
    pub calls: Mutex<Vec<InstancesCall>>,
    failure: Mutex<Option<IntegrationsError>>,
}

impl FakeCalendar {
    pub fn set_instances(&self, event_id: &str, events: Vec<GoogleCalendarEvent>) {
        self.answers
            .lock()
            .unwrap()
            .insert(event_id.to_owned(), events);
    }
    pub fn fail_with(&self, e: Option<IntegrationsError>) {
        *self.failure.lock().unwrap() = e;
    }
    pub fn calls(&self) -> Vec<InstancesCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl GoogleCalendar for FakeCalendar {
    async fn instances(
        &self,
        _cx: &Ctx,
        connection_id: ConnectionId,
        event_id: &str,
        time_min: Timestamp,
        time_max: Timestamp,
    ) -> Result<Vec<GoogleCalendarEvent>, IntegrationsError> {
        self.calls.lock().unwrap().push(InstancesCall {
            connection: connection_id,
            event_id: event_id.to_owned(),
            time_min,
            time_max,
        });
        if let Some(e) = self.failure.lock().unwrap().clone() {
            return Err(e);
        }
        Ok(self
            .answers
            .lock()
            .unwrap()
            .get(event_id)
            .cloned()
            .unwrap_or_default())
    }
}

/// An Inbox stand-in that remembers what was resolved.
#[derive(Default)]
pub struct FakeInbox {
    pub resolved: Mutex<Vec<(String, String)>>,
    pub raised: Mutex<Vec<InboxDraft>>,
}

#[async_trait]
impl InboxService for FakeInbox {
    async fn raise(&self, _cx: &Ctx, draft: InboxDraft) -> Result<RaiseOutcome, ShellError> {
        self.raised.lock().unwrap().push(draft);
        Ok(RaiseOutcome::default())
    }
    async fn resolve(&self, _cx: &Ctx, type_id: &str, dedupe_key: &str) -> Result<u32, ShellError> {
        self.resolved
            .lock()
            .unwrap()
            .push((type_id.to_owned(), dedupe_key.to_owned()));
        Ok(1)
    }
}

/// The connection id every synthetic event of user `n` comes through.
pub fn connection_of(n: u128) -> Uuid {
    Uuid::from_u128(0x00c0_0000 + n)
}

pub fn email_of(n: u128) -> &'static str {
    match n {
        1 => "ada@wrapt.example",
        2 => "ben@wrapt.example",
        3 => "cleo@wrapt.example",
        4 => "dev@wrapt.example",
        _ => "pat@northwind.example",
    }
}

/// One synthetic Google Calendar event, as one user's calendar shows it.
#[derive(Clone)]
pub struct Cal {
    pub id: String,
    pub owner: u128,
    pub ical_uid: Option<String>,
    pub recurring: Option<String>,
    pub original_start: Option<String>,
    pub master: bool,
    pub status: &'static str,
    pub visibility: &'static str,
    pub start: String,
    pub end: String,
    pub title: String,
    pub organiser: &'static str,
    /// (email, response status)
    pub attendees: Vec<(&'static str, &'static str)>,
    pub meet: Option<&'static str>,
    pub zoom: Option<&'static str>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub updated: String,
    pub minimized: bool,
    pub tombstone: bool,
    /// `start` and `end` are dates (`YYYY-MM-DD`, `end` exclusive), not moments.
    pub all_day: bool,
    /// Leave `end` out of the payload.
    pub no_end: bool,
}

impl Cal {
    /// A weekly customer call organised by Ada, with Ben and Pat invited; owned by Ada's calendar.
    pub fn new(id: &str, start: &str, end: &str) -> Self {
        Self {
            id: id.to_owned(),
            owner: 1,
            ical_uid: None,
            recurring: None,
            original_start: None,
            master: false,
            status: "confirmed",
            visibility: "default",
            start: start.to_owned(),
            end: end.to_owned(),
            title: "Fictional customer call".to_owned(),
            organiser: "ada@wrapt.example",
            attendees: vec![
                ("ada@wrapt.example", "accepted"),
                ("ben@wrapt.example", "needsAction"),
                ("pat@northwind.example", "accepted"),
            ],
            meet: Some("abc-defg-hij"),
            zoom: None,
            location: None,
            description: None,
            updated: "2026-10-20T08:00:00Z".to_owned(),
            minimized: false,
            tombstone: false,
            all_day: false,
            no_end: false,
        }
    }
    /// An all-day event: `first_day` and the exclusive `end_date` (Google's convention) are dates.
    pub fn all_day(id: &str, first_day: &str, end_date_exclusive: &str) -> Self {
        let mut c = Self::new(id, first_day, end_date_exclusive).no_conference();
        c.all_day = true;
        c
    }
    /// Leaves the end out of the payload.
    pub fn without_end(mut self) -> Self {
        self.no_end = true;
        self
    }
    /// A cancelled entry that carries only the id (Google's deletion marker).
    pub fn tombstone(mut self) -> Self {
        self.status = "cancelled";
        self.tombstone = true;
        self
    }
    pub fn by(mut self, owner: u128) -> Self {
        self.owner = owner;
        self
    }
    pub fn ical(mut self, uid: &str) -> Self {
        self.ical_uid = Some(uid.to_owned());
        self
    }
    pub fn instance_of(mut self, master: &str, original_start: &str) -> Self {
        self.recurring = Some(master.to_owned());
        self.original_start = Some(original_start.to_owned());
        self
    }
    pub fn master(mut self) -> Self {
        self.master = true;
        self
    }
    pub fn cancelled(mut self) -> Self {
        self.status = "cancelled";
        self
    }
    pub fn private(mut self) -> Self {
        self.visibility = "private";
        self.minimized = true;
        self
    }
    pub fn titled(mut self, t: &str) -> Self {
        self.title = t.to_owned();
        self
    }
    pub fn organised_by(mut self, email: &'static str) -> Self {
        self.organiser = email;
        self
    }
    pub fn with_attendees(mut self, a: Vec<(&'static str, &'static str)>) -> Self {
        self.attendees = a;
        self
    }
    pub fn respond(mut self, email: &str, status: &'static str) -> Self {
        for a in &mut self.attendees {
            if a.0 == email {
                a.1 = status;
            }
        }
        self
    }
    pub fn meet(mut self, code: &'static str) -> Self {
        self.meet = Some(code);
        self.zoom = None;
        self
    }
    pub fn zoom(mut self, id: &'static str) -> Self {
        self.zoom = Some(id);
        self.meet = None;
        self
    }
    pub fn no_conference(mut self) -> Self {
        self.meet = None;
        self.zoom = None;
        self
    }
    pub fn describe(mut self, d: &str) -> Self {
        self.description = Some(d.to_owned());
        self
    }
    pub fn updated(mut self, at: &str) -> Self {
        self.updated = at.to_owned();
        self
    }

    pub fn event(&self) -> GoogleCalendarEvent {
        let time = |t: &str| json!({"date_time": t, "time_zone": "UTC"});
        let all_day = self.all_day;
        let when = move |t: &str| {
            if all_day {
                json!({"date": t})
            } else {
                json!({"date_time": t, "time_zone": "UTC"})
            }
        };
        if self.tombstone {
            return serde_json::from_value(
                json!({"id": self.id, "status": "cancelled", "visibility": "default", "updated": self.updated}),
            )
            .unwrap();
        }
        let mut v = json!({
            "id": self.id,
            "status": self.status,
            "visibility": self.visibility,
            "start": when(&self.start),
            "end": when(&self.end),
            "updated": self.updated,
            "etag": format!("\"{}\"", self.updated),
        });
        let o = v.as_object_mut().unwrap();
        if self.no_end {
            o.remove("end");
        }
        if let Some(u) = &self.ical_uid {
            o.insert("ical_uid".into(), json!(u));
        }
        if let Some(r) = &self.recurring {
            o.insert("recurring_event_id".into(), json!(r));
        }
        if let Some(s) = &self.original_start {
            o.insert("original_start".into(), time(s));
        }
        if self.master {
            o.insert("recurrence".into(), json!(["RRULE:FREQ=WEEKLY"]));
        }
        if self.minimized {
            o.insert("minimized".into(), json!(true));
            return serde_json::from_value(v).unwrap();
        }
        o.insert("summary".into(), json!(self.title));
        o.insert("organizer".into(), json!({"email": self.organiser}));
        o.insert(
            "attendees".into(),
            Value::Array(
                self.attendees
                    .iter()
                    .map(|(e, r)| {
                        json!({"email": e, "response_status": r, "organizer": *e == self.organiser})
                    })
                    .collect(),
            ),
        );
        if let Some(code) = self.meet {
            o.insert(
                "conference".into(),
                json!({"solution_type": "hangoutsMeet", "conference_id": code, "entry_points": [
                    {"entry_point_type": "video",
                     "uri": format!("https://meet.google.com/{code}"), "meeting_code": code}]}),
            );
        }
        if let Some(id) = self.zoom {
            o.insert(
                "conference".into(),
                json!({"solution_type": "addOn", "entry_points": [
                    {"entry_point_type": "video",
                     "uri": format!("https://acme.zoom.us/j/{id}?pwd=hunter2")}]}),
            );
        }
        if let Some(l) = &self.location {
            o.insert("location".into(), json!(l));
        }
        if let Some(d) = &self.description {
            o.insert("description".into(), json!(d));
        }
        serde_json::from_value(v).unwrap()
    }

    pub fn payload(&self, listing: Option<Uuid>) -> GoogleCalendarEventSyncedV1 {
        GoogleCalendarEventSyncedV1 {
            connection_id: connection_of(self.owner),
            owner_user_id: user(self.owner).as_uuid(),
            account_email: Some(email_of(self.owner).to_owned()),
            calendar_id: "primary".to_owned(),
            listing_id: listing,
            event: self.event(),
        }
    }
}

pub fn resynced(owner: u128, listing: Uuid, window_start: &str) -> GoogleCalendarResyncedV1 {
    GoogleCalendarResyncedV1 {
        connection_id: connection_of(owner),
        owner_user_id: user(owner).as_uuid(),
        calendar_id: "primary".to_owned(),
        listing_id: listing,
        started_at: ts("2026-10-20T13:00:00Z"),
        window_start: ts(window_start),
        item_count: 0,
    }
}
