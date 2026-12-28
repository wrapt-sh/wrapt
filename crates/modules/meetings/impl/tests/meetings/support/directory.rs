//! A stand-in for the Directory's participant links (DR4): whether it serves and what it answers,
//! scripted by the test. Meetings never reads the Directory itself.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_crm_api::{MatchRequest, Matches};
use wrapt_meetings::{DirectoryLinkError, DirectoryLinks, GuestMeeting, ParticipantDirectory};

/// Does not serve until a test says so.
#[derive(Default)]
pub struct FakeDirectory {
    serving: AtomicBool,
    answer: Mutex<Option<Result<DirectoryLinks, DirectoryLinkError>>>,
    requests: Mutex<Vec<MatchRequest>>,
    asserted: Mutex<Vec<Vec<String>>>,
    offered: Mutex<Vec<GuestMeeting>>,
    refused: Mutex<Option<DirectoryLinkError>>,
}

impl FakeDirectory {
    pub fn serve(&self, on: bool) {
        self.serving.store(on, Ordering::SeqCst);
    }

    /// The links of every following `link`: `matches` (no suggestions) and the known people.
    pub fn answer(&self, matches: Matches, persons: &[(&str, &str, &str)]) {
        let persons: HashMap<String, (String, String)> = persons
            .iter()
            .map(|(email, key, name)| {
                ((*email).to_owned(), ((*key).to_owned(), (*name).to_owned()))
            })
            .collect();
        *self.answer.lock().unwrap() = Some(Ok(DirectoryLinks { matches, persons }));
    }

    pub fn fail(&self, error: DirectoryLinkError) {
        *self.answer.lock().unwrap() = Some(Err(error));
    }

    /// The addresses of every `assert_matched` call, in order.
    pub fn asserted(&self) -> Vec<Vec<String>> {
        self.asserted.lock().unwrap().clone()
    }

    /// The meetings of every `create_guests` call, in order.
    pub fn offered(&self) -> Vec<GuestMeeting> {
        self.offered.lock().unwrap().clone()
    }

    /// The next `create_guests` answers `error`.
    pub fn refuse_guests(&self, error: DirectoryLinkError) {
        *self.refused.lock().unwrap() = Some(error);
    }

    pub fn requests(&self) -> Vec<MatchRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ParticipantDirectory for FakeDirectory {
    async fn serves(&self, _: &Ctx) -> bool {
        self.serving.load(Ordering::SeqCst)
    }

    async fn assert_matched(&self, _: &Ctx, emails: &[String]) -> Result<(), DirectoryLinkError> {
        self.asserted.lock().unwrap().push(emails.to_vec());
        Ok(())
    }

    async fn create_guests(
        &self,
        _: &Ctx,
        meeting: &GuestMeeting,
    ) -> Result<(), DirectoryLinkError> {
        self.offered.lock().unwrap().push(meeting.clone());
        self.refused.lock().unwrap().take().map_or(Ok(()), Err)
    }

    async fn link(
        &self,
        _: &Ctx,
        request: MatchRequest,
    ) -> Result<DirectoryLinks, DirectoryLinkError> {
        self.requests.lock().unwrap().push(request);
        self.answer
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(Err(DirectoryLinkError::Unavailable))
    }
}
