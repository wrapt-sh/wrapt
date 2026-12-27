//! Canned owner listings and caller capture; every other files operation is unavailable.
#![allow(dead_code, clippy::unwrap_used)]

use std::{collections::HashMap, sync::Mutex};
use uuid::Uuid;
use wrapt_core::{Ctx, principal::Principal, refs::Ref};
use wrapt_files_api::{
    CompletedPart, DownloadUrl, FileMeta, FilesError, FilesService, RegisterUpload, UploadState,
    UploadTicket, UploadUrls,
};

#[derive(Default)]
pub struct TestFiles {
    owners: Mutex<HashMap<String, Vec<FileMeta>>>,
    error: Mutex<Option<FilesError>>,
    calls: Mutex<Vec<(Principal, Ref)>>,
    purges: Mutex<Vec<String>>,
    purge_failures: Mutex<u32>,
    purge_state: Mutex<(u64, u64)>,
}

impl TestFiles {
    pub fn set(&self, owner: &str, files: Vec<FileMeta>) {
        self.owners.lock().unwrap().insert(owner.into(), files);
    }

    pub fn fail(&self, error: FilesError) {
        *self.error.lock().unwrap() = Some(error);
    }

    /// The next `n` owner-prefix purges fail with `Unavailable` (an object-store failure).
    pub fn fail_purges(&self, n: u32) {
        *self.purge_failures.lock().unwrap() = n;
    }

    /// What `purge_owner_prefix` reports as `(remaining, held)`.
    pub fn set_purge_progress(&self, remaining: u64, held: u64) {
        *self.purge_state.lock().unwrap() = (remaining, held);
    }

    /// The prefixes purged so far, one entry per call.
    pub fn purges(&self) -> Vec<String> {
        self.purges.lock().unwrap().clone()
    }

    pub fn calls(&self) -> Vec<(Principal, Ref)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl FilesService for TestFiles {
    async fn list_for_owner(&self, cx: &Ctx, owner: &Ref) -> Result<Vec<FileMeta>, FilesError> {
        self.calls
            .lock()
            .unwrap()
            .push((cx.principal().clone(), owner.clone()));
        if let Some(error) = self.error.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(self
            .owners
            .lock()
            .unwrap()
            .get(&owner.to_string())
            .cloned()
            .unwrap_or_default())
    }

    async fn register_upload(
        &self,
        _: &Ctx,
        _: RegisterUpload,
    ) -> Result<UploadTicket, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn upload(&self, _: &Ctx, _: Uuid) -> Result<UploadState, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn refresh_upload(
        &self,
        _: &Ctx,
        _: Uuid,
        _: Option<Vec<u32>>,
    ) -> Result<UploadUrls, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn complete_upload(
        &self,
        _: &Ctx,
        _: Uuid,
        _: Vec<CompletedPart>,
    ) -> Result<FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn get(&self, _: &Ctx, _: Uuid) -> Result<FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn download_url(&self, _: &Ctx, _: Uuid) -> Result<DownloadUrl, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn delete(&self, _: &Ctx, _: Uuid) -> Result<(), FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn purge_owner_prefix(
        &self,
        _: &Ctx,
        prefix: &str,
    ) -> Result<wrapt_files_api::PurgeProgress, FilesError> {
        self.purges.lock().unwrap().push(prefix.to_owned());
        let mut failures = self.purge_failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return Err(FilesError::Unavailable);
        }
        drop(failures);
        let (remaining, held) = *self.purge_state.lock().unwrap();
        Ok(wrapt_files_api::PurgeProgress { remaining, held })
    }
    async fn set_legal_hold(&self, _: &Ctx, _: Uuid, _: bool) -> Result<FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }
}
