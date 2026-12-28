//! The merge and the undo over REST (ADR-0126 sections 8, 9 and 13, plan DR5c part 2). The rules
//! are [`DirectoryMerges`]'s: administrators only (never an agent), who can read and write both
//! rows. This module resolves the keys, checks the request's shape and maps the failures; nothing
//! here decides who may merge, so REST can never allow what the merger refuses. There is no
//! proposal path: an agent's merge is refused.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_directory_api::{DirectoryError, EntityKind, MergeChoices, UnmergeDone};

use super::dto::{
    DirectoryKept, DirectoryMergeBody, DirectoryMergeDone, DirectoryRestored, DirectoryUnmergeDone,
};
use super::{DirectoryHttp, is_admin};
use crate::peek::{Failed, parse_ref};

/// Why a merge or an undo has no answer.
#[derive(Debug)]
pub(crate) enum Refused {
    /// Not an administrator (or an agent).
    Forbidden,
    /// An unknown, erased or unrelated record.
    NotFound,
    /// The request breaks a rule of its shape.
    Invalid(&'static str),
    /// The Directory refused.
    Directory(DirectoryError),
    /// The database failed.
    Internal(String),
}

impl From<Failed> for Refused {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::NotFound => Self::NotFound,
            Failed::Forbidden => Self::Forbidden,
            Failed::Internal(error) => Self::Internal(error),
        }
    }
}

impl From<DirectoryError> for Refused {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

fn invalid_choices(kind: EntityKind, body: &DirectoryMergeBody) -> bool {
    let c = body.choices.unwrap_or_default();
    match kind {
        EntityKind::Person => c.name.is_some(),
        EntityKind::Organization => c.display_name.is_some() || c.primary_email.is_some(),
    }
}

impl DirectoryHttp {
    /// Merges `body.from` into `reference`.
    pub(crate) async fn merge(
        &self,
        cx: &Ctx,
        reference: &str,
        body: DirectoryMergeBody,
    ) -> Result<DirectoryMergeDone, Refused> {
        if !is_admin(cx) {
            return Err(Refused::Forbidden);
        }
        let (kind, into_number) = parse_ref(reference).ok_or(Refused::NotFound)?;
        let (from_kind, from_number) = parse_ref(&body.from).ok_or(Refused::Invalid(
            "`from` must be a person or organization key.",
        ))?;
        if from_kind != kind {
            return Err(Refused::Invalid(
                "A person merges with a person and an organization with an organization.",
            ));
        }
        if from_number == into_number {
            return Err(Refused::Invalid("A record cannot be merged into itself."));
        }
        if invalid_choices(kind, &body) {
            return Err(Refused::Invalid(
                "The choices name a field the records do not have.",
            ));
        }

        let (Some(from), Some(into)) = self
            .reader
            .merge_ids(cx, kind, from_number, into_number)
            .await?
        else {
            return Err(Refused::NotFound);
        };

        let choices = body.choices.unwrap_or_default();
        let choices = MergeChoices {
            display_name: choices.display_name.map(Into::into),
            primary_email: choices.primary_email.map(Into::into),
            name: choices.name.map(Into::into),
        };
        let done = match kind {
            EntityKind::Person => {
                self.merges
                    .merge_person_with(cx, from, into, &choices)
                    .await?
            }
            EntityKind::Organization => {
                self.merges
                    .merge_organization_with(cx, from, into, &choices)
                    .await?
            }
        };

        let undo_until = self
            .reader
            .undo_until(cx, done.merge_record)
            .await?
            .ok_or_else(|| Refused::Internal("a merge record without a window".to_owned()))?;
        Ok(DirectoryMergeDone {
            merge_id: done.merge_record,
            from_ref: done.loser_ref,
            into_ref: done.survivor_ref,
            undo_until,
        })
    }

    /// Undoes the merge `merge_id`, addressed by one of its two records.
    pub(crate) async fn unmerge(
        &self,
        cx: &Ctx,
        reference: &str,
        merge_id: Uuid,
    ) -> Result<DirectoryUnmergeDone, Refused> {
        if !is_admin(cx) {
            return Err(Refused::Forbidden);
        }
        let (kind, number) = parse_ref(reference).ok_or(Refused::NotFound)?;
        let (Some(id), Some((from, into))) =
            self.reader.unmerge_ends(cx, kind, number, merge_id).await?
        else {
            return Err(Refused::NotFound);
        };
        if id != from && id != into {
            return Err(Refused::NotFound);
        }
        let done = self.merges.unmerge(cx, merge_id).await?;
        Ok(unmerged(done))
    }
}

fn unmerged(done: UnmergeDone) -> DirectoryUnmergeDone {
    DirectoryUnmergeDone {
        merge_id: done.merge_record,
        from_ref: done.from_ref,
        into_ref: done.into_ref,
        kept: done
            .kept
            .into_iter()
            .map(|k| DirectoryKept {
                table: k.table,
                id: k.id,
                field: k.field,
                reason: k.reason,
            })
            .collect(),
        restored: DirectoryRestored {
            identifiers: done.restored.identifiers,
            assertions: done.restored.assertions,
            relations: done.restored.relations,
            graph_links: done.restored.graph_links,
            aliases: done.restored.aliases,
            attributes: done.restored.attributes,
        },
    }
}
