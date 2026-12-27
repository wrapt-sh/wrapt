//! Field-level `crm.pii` (CC4 D7, PRD-10 section 11): emails, phones and LinkedIn URLs are masked
//! for a viewer without `dc:crm.pii`. One function per value kind, used by every surface.

use wrapt_authz::{effective_classes, is_system};
use wrapt_core::principal::{DataClass, Principal};

/// The mask character, a bullet.
const BULLET: char = '\u{2022}';

/// Whether `p` may see emails, phones and LinkedIn URLs in the clear. The platform's own
/// principal holds every class.
#[must_use]
pub(crate) fn can_see(p: &Principal) -> bool {
    is_system(p) || effective_classes(p).contains(DataClass::CrmPii)
}

/// `jonas@kestrel-robotics.example` becomes `j•••@kestrel-robotics.example`.
#[must_use]
pub(crate) fn mask_email(email: &str) -> String {
    match email.rsplit_once('@') {
        Some((local, domain)) => {
            let first: String = local.chars().take(1).collect();
            format!("{first}{BULLET}{BULLET}{BULLET}@{domain}")
        }
        None => format!("{BULLET}{BULLET}{BULLET}"),
    }
}

/// Three bullets and the last two digits: `•••42`; no digits gives three bullets.
#[must_use]
pub(crate) fn mask_phone(phone: &str) -> String {
    let digits: Vec<char> = phone.chars().filter(char::is_ascii_digit).collect();
    let tail: String = digits[digits.len().saturating_sub(2)..].iter().collect();
    format!("{BULLET}{BULLET}{BULLET}{tail}")
}

/// A value masked for a viewer: the clear text or its mask.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Viewer {
    clear: bool,
}

impl Viewer {
    pub(crate) fn of(p: &Principal) -> Self {
        Self { clear: can_see(p) }
    }

    pub(crate) fn email(self, email: &str) -> String {
        if self.clear {
            email.to_owned()
        } else {
            mask_email(email)
        }
    }

    pub(crate) fn phone(self, phone: Option<&str>) -> Option<String> {
        phone.map(|p| {
            if self.clear {
                p.to_owned()
            } else {
                mask_phone(p)
            }
        })
    }

    pub(crate) fn linkedin(self, url: Option<&str>) -> Option<String> {
        if self.clear {
            url.map(str::to_owned)
        } else {
            None
        }
    }

    /// Whether something was hidden: a masked viewer and at least one PII value present.
    pub(crate) fn masked(self, any_value: bool) -> bool {
        !self.clear && any_value
    }
}
