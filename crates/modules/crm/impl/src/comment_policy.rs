//! Who may comment on CRM entities (CC4 D19): readers may comment on companies and deals while
//! the module is on; persons refuse comments (personal data that the privacy operations do not
//! cover). The shell's comment service asks after its own `decide(Comment)`.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::{Ctx, refs::Prefix};
use wrapt_crm_api::{COMPANY, DEAL, PERSON};
use wrapt_shell_api::{CommentPolicy, ShellError, Target};

use crate::{ENABLED, LateCrm};

/// The CRM's comment policies, one per prefix, for the shell registry. The handle is filled by
/// the shell adapter's first job factory; an unfilled handle answers `Unavailable`, never a
/// silent yes.
#[must_use]
pub fn comment_policies(late: LateCrm) -> Vec<(Prefix, Arc<dyn CommentPolicy>)> {
    vec![
        (COMPANY, Arc::new(Comments::new(late.clone(), true))),
        (DEAL, Arc::new(Comments::new(late.clone(), true))),
        (PERSON, Arc::new(Comments::new(late, false))),
    ]
}

struct Comments {
    late: LateCrm,
    allowed: bool,
}

impl Comments {
    const fn new(late: LateCrm, allowed: bool) -> Self {
        Self { late, allowed }
    }
}

#[async_trait]
impl CommentPolicy for Comments {
    async fn may_comment(&self, cx: &Ctx, _subject: &Target) -> Result<bool, ShellError> {
        let deps = self
            .late
            .deps()
            .ok_or_else(|| ShellError::Unavailable("crm".to_owned()))?;
        Ok(self.allowed && deps.settings.is_on(&ENABLED, cx.principal()))
    }
}
